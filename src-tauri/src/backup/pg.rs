//! Postgres dump built from the system catalogs. Names come out schema-qualified because
//! the dump transaction runs with an empty search_path, the same trick pg_dump uses.

use std::collections::{HashMap, HashSet};

use futures_util::TryStreamExt;
use sqlx::{AssertSqlSafe, Row};
use sqlx::postgres::{PgConnectOptions, PgConnection};

use super::{Content, Header, Job, Output, Selection, Summary, quote_ident, topo};
use crate::driver::Result;

fn err(e: sqlx::Error) -> String {
    e.to_string()
}

/// Not part of any extension (extension objects come back with CREATE EXTENSION).
const NOT_EXT: &str =
    "NOT EXISTS (SELECT 1 FROM pg_depend x WHERE x.classid = '{cat}'::regclass AND x.objid = {oid} AND x.deptype = 'e')";

fn not_ext(cat: &str, oid: &str) -> String {
    NOT_EXT.replace("{cat}", cat).replace("{oid}", oid)
}

struct Rel {
    oid: i64,
    schema: String,
    name: String,
    kind: String,
    qname: String,
    /// Parent of a partition.
    parent: Option<i64>,
    unlogged: bool,
}

pub async fn dump(opts: &PgConnectOptions, sel: &Selection, out: &mut Output, job: &Job) -> Result<Summary> {
    let mut c = super::pg_connect(opts, job).await?;
    let r = dump_on(&mut c, sel, out, job).await;
    super::pg_close(c, job).await;
    job.outcome(r)
}

/// Run a one-column query whose only parameter is `$1` (schema names or relation oids).
async fn strings<T: sqlx::Type<sqlx::Postgres> + for<'q> sqlx::Encode<'q, sqlx::Postgres> + Send>(
    c: &mut PgConnection,
    sql: &str,
    param: T,
) -> Result<Vec<String>> {
    sqlx::query_scalar(AssertSqlSafe(sql)).bind(param).fetch_all(&mut *c).await.map_err(err)
}

async fn dump_on(c: &mut PgConnection, sel: &Selection, out: &mut Output, job: &Job) -> Result<Summary> {
    // One snapshot for the whole dump, so tables written minutes apart still agree.
    sqlx::query("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").execute(&mut *c).await.map_err(err)?;
    sqlx::query("SELECT pg_catalog.set_config('search_path', '', true)").execute(&mut *c).await.map_err(err)?;
    let (version, db, version_text): (i32, String, String) = sqlx::query_as(
        "SELECT current_setting('server_version_num')::int, current_database()::text, current_setting('server_version')",
    )
    .fetch_one(&mut *c)
    .await
    .map_err(err)?;
    if version < 130000 {
        return Err(format!("Postgres {version_text} is too old for backup; 13 or newer is needed"));
    }

    let mut warnings = Vec::new();
    let rels = relations(c, sel, &mut warnings).await?;
    let oids: Vec<i64> = rels.iter().map(|r| r.oid).collect();
    let schemas = &sel.schemas;
    let ddl = sel.content != Content::DataOnly;
    let data = sel.content != Content::SchemaOnly;

    let header = Header { dialect: "postgres".into(), schemas: schemas.clone(), whole: sel.tables.is_none(), content: sel.content };
    out.put(&header.line())?;
    out.put(&format!(
        "-- Database {db}, Postgres {version_text}\n\
         SET client_encoding = 'UTF8';\n\
         SET standard_conforming_strings = on;\n\
         SET check_function_bodies = false;\n\
         SET client_min_messages = warning;\n\
         SET statement_timeout = 0;\n\
         SET idle_in_transaction_session_timeout = 0;\n\
         SET lock_timeout = 0;\n\
         SELECT pg_catalog.set_config('search_path', '', false);\n\n"
    ))?;

    let total = rels.len() as u64 + 2;
    if ddl {
        job.progress(0, total, "schema");
        let exts: Vec<(String, String)> = sqlx::query_as(
            "SELECT format('CREATE EXTENSION IF NOT EXISTS %I WITH SCHEMA %I;', e.extname, n.nspname), n.nspname::text
             FROM pg_extension e JOIN pg_namespace n ON n.oid = e.extnamespace
             WHERE e.extname <> 'plpgsql' ORDER BY e.oid",
        )
        .fetch_all(&mut *c)
        .await
        .map_err(err)?;
        let mut all_schemas: Vec<&String> = schemas.iter().collect();
        all_schemas.extend(exts.iter().map(|(_, s)| s).filter(|s| !schemas.contains(s)));
        for s in all_schemas {
            out.put(&format!("CREATE SCHEMA IF NOT EXISTS {};\n", quote_ident(s)))?;
        }
        for (e, _) in &exts {
            out.put(&format!("{e}\n"))?;
        }
        section(out, "Types", &strings(c, &types_sql(), schemas).await?)?;
        let seqs = sequences(c, schemas, &oids).await?;
        section(out, "Sequences", &seqs.iter().map(|s| s.create.clone()).collect::<Vec<_>>())?;

        let funcs: Vec<(String, bool)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT pg_get_functiondef(p.oid) || ';',
                    EXISTS (SELECT 1 FROM pg_depend d
                            WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid
                              AND (d.refclassid = 'pg_class'::regclass
                                   OR (d.refclassid = 'pg_type'::regclass AND EXISTS
                                       (SELECT 1 FROM pg_type t JOIN pg_class r ON r.oid = t.typrelid
                                        WHERE t.oid = d.refobjid AND r.relkind IN ('r','p','v','m','f')))))
             FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
             WHERE n.nspname = ANY($1) AND p.prokind IN ('f','p','w') AND {}
             ORDER BY p.oid",
            not_ext("pg_proc", "p.oid")
        )))
        .bind(schemas)
        .fetch_all(&mut *c)
        .await
        .map_err(err)?;
        let (late, early): (Vec<_>, Vec<_>) = funcs.into_iter().partition(|(_, late)| *late);
        let late_functions: Vec<String> = late.into_iter().map(|(f, _)| f).collect();
        section(out, "Functions", &early.into_iter().map(|(f, _)| f).collect::<Vec<_>>())?;

        out.put("\n-- Tables\n")?;
        for r in rels.iter().filter(|r| matches!(r.kind.as_str(), "r" | "p")) {
            out.put(&create_table(c, r, &rels).await?)?;
        }
        // Functions using a table's row type, or SQL-standard bodies reading tables, need the tables first.
        section(out, "Functions using table row types", &late_functions)?;
    }

    let mut done = 1;
    if data {
        out.put("\n-- Data\n")?;
        let fks: Vec<(i64, i64)> =
            sqlx::query_as("SELECT conrelid::int8, confrelid::int8 FROM pg_constraint WHERE contype = 'f' AND conrelid::int8 = ANY($1)")
                .bind(&oids)
                .fetch_all(&mut *c)
                .await
                .map_err(err)?;
        // Referenced tables first, so a data-only dump loads into tables that already have FKs.
        let order = topo(&rels.iter().filter(|r| r.kind == "r").map(|r| r.oid).collect::<Vec<_>>(), &fks);
        let by_oid: HashMap<i64, &Rel> = rels.iter().map(|r| (r.oid, r)).collect();
        for oid in order {
            job.check()?;
            let r = by_oid[&oid];
            job.progress(done, total, format!("{}.{}", r.schema, r.name));
            done += 1;
            copy_out(c, r, out, job).await?;
        }
        out.put("\n-- Sequence values\n")?;
        for s in sequences(c, schemas, &oids).await? {
            if let Some(v) = s.setval {
                out.put(&format!("{v}\n"))?;
            }
        }
        section(out, "", &strings(c, IDENTITY_SETVAL, &oids).await?)?;
    }

    if ddl {
        job.progress(done, total, "constraints and indexes");
        let seqs = sequences(c, schemas, &oids).await?;
        section(out, "Sequence ownership", &seqs.into_iter().filter_map(|s| s.owned_by).collect::<Vec<_>>())?;
        let cons: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT format('ALTER TABLE %s ADD CONSTRAINT %I %s;', co.conrelid::regclass, co.conname, pg_get_constraintdef(co.oid)),
                    co.contype::text, co.confrelid::int8
             FROM pg_constraint co
             WHERE co.conrelid::int8 = ANY($1) AND co.contype IN ('p','u','x','c','f') AND co.conislocal AND co.conparentid = 0
             ORDER BY CASE co.contype WHEN 'p' THEN 0 WHEN 'u' THEN 1 WHEN 'x' THEN 2 WHEN 'c' THEN 3 ELSE 4 END, co.oid",
        )
        .bind(&oids)
        .fetch_all(&mut *c)
        .await
        .map_err(err)?;
        let (fks, keys): (Vec<_>, Vec<_>) = cons.into_iter().partition(|(_, t, _)| t == "f");
        section(out, "Constraints", &keys.into_iter().map(|(s, _, _)| s).collect::<Vec<_>>())?;
        let table_oids: Vec<i64> = rels.iter().filter(|r| matches!(r.kind.as_str(), "r" | "p")).map(|r| r.oid).collect();
        section(out, "Indexes", &indexes(c, &table_oids).await?)?;
        section(out, "Views", &views(c, &rels).await?)?;
        let mat_oids: Vec<i64> = rels.iter().filter(|r| r.kind == "m").map(|r| r.oid).collect();
        section(out, "Materialized view indexes", &indexes(c, &mat_oids).await?)?;

        let fk_skipped = fks.iter().filter(|(_, _, to)| !oids.contains(to)).count();
        if fk_skipped > 0 {
            warnings.push(format!("{fk_skipped} foreign key(s) left out: they point at tables not in this backup"));
        }
        section(out, "Foreign keys", &fks.into_iter().filter(|(_, _, to)| oids.contains(to)).map(|(s, _, _)| s).collect::<Vec<_>>())?;
        section(
            out,
            "Triggers",
            &strings(
                c,
                "SELECT pg_get_triggerdef(oid) || ';' FROM pg_trigger
                 WHERE tgrelid::int8 = ANY($1) AND NOT tgisinternal AND tgparentid = 0 ORDER BY oid",
                &oids,
            )
            .await?,
        )?;
        if data {
            let refresh: Vec<_> = rels.iter().filter(|r| r.kind == "m").map(|r| format!("REFRESH MATERIALIZED VIEW {};", r.qname)).collect();
            section(out, "Materialized view data", &refresh)?;
        }
        section(out, "Comments", &strings(c, COMMENTS, &oids).await?)?;
        let skipped: Vec<(String, i64)> = sqlx::query_as(AssertSqlSafe(skipped_sql())).bind(schemas).bind(&oids).fetch_all(&mut *c).await.map_err(err)?;
        for (what, n) in skipped.into_iter().filter(|(_, n)| *n > 0) {
            warnings.push(format!("{n} {what} not included"));
        }
    }
    sqlx::query("COMMIT").execute(&mut *c).await.map_err(err)?;
    job.progress(total, total, "done");
    Ok(Summary { warnings, bytes: 0 })
}

fn section(out: &mut Output, title: &str, stmts: &[String]) -> Result<()> {
    if stmts.is_empty() {
        return Ok(());
    }
    if !title.is_empty() {
        out.put(&format!("\n-- {title}\n"))?;
    }
    for s in stmts {
        out.put(s)?;
        out.put("\n")?;
    }
    Ok(())
}

async fn relations(c: &mut PgConnection, sel: &Selection, warnings: &mut Vec<String>) -> Result<Vec<Rel>> {
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT c.oid::int8, n.nspname::text, c.relname::text, c.relkind::text, c.oid::regclass::text,
                CASE WHEN c.relispartition THEN (SELECT i.inhparent::int8 FROM pg_inherits i WHERE i.inhrelid = c.oid) END,
                c.relpersistence = 'u'
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = ANY($1) AND c.relkind IN ('r','p','v','m','f') AND {}
         ORDER BY c.oid",
        not_ext("pg_class", "c.oid")
    )))
    .bind(&sel.schemas)
    .fetch_all(&mut *c)
    .await
    .map_err(err)?;
    let all: Vec<Rel> = rows
        .into_iter()
        .map(|r| Rel {
            oid: r.get(0),
            schema: r.get(1),
            name: r.get(2),
            kind: r.get(3),
            qname: r.get(4),
            parent: r.get(5),
            unlogged: r.get(6),
        })
        .collect();
    // Partitions are hidden in the explorer: they come along with their parent table.
    let mut keep: HashSet<i64> = all.iter().filter(|r| r.parent.is_none() && sel.wants(&r.schema, &r.name)).map(|r| r.oid).collect();
    loop {
        let more: Vec<i64> = all.iter().filter(|r| !keep.contains(&r.oid) && r.parent.is_some_and(|p| keep.contains(&p))).map(|r| r.oid).collect();
        if more.is_empty() {
            break;
        }
        keep.extend(more);
    }
    let foreign = all.iter().filter(|r| keep.contains(&r.oid) && r.kind == "f").count();
    if foreign > 0 {
        warnings.push(format!("{foreign} foreign table(s) not included"));
    }
    let mut kept: Vec<Rel> = all.into_iter().filter(|r| keep.contains(&r.oid) && r.kind != "f").collect();
    // A partition must come after its parent; parents may have a higher oid after ATTACH.
    let depth = |r: &Rel, all: &[Rel]| {
        let mut d = 0;
        let mut p = r.parent;
        while let Some(o) = p {
            d += 1;
            p = all.iter().find(|x| x.oid == o).and_then(|x| x.parent);
        }
        d
    };
    let depths: HashMap<i64, usize> = kept.iter().map(|r| (r.oid, depth(r, &kept))).collect();
    kept.sort_by_key(|r| (depths[&r.oid], r.oid));
    Ok(kept)
}

fn types_sql() -> String {
    format!(
        "SELECT CASE t.typtype
           WHEN 'e' THEN format('CREATE TYPE %s AS ENUM (%s);', t.oid::regtype,
             (SELECT string_agg(quote_literal(e.enumlabel), ', ' ORDER BY e.enumsortorder) FROM pg_enum e WHERE e.enumtypid = t.oid))
           WHEN 'd' THEN format('CREATE DOMAIN %s AS %s%s%s%s;', t.oid::regtype, format_type(t.typbasetype, t.typtypmod),
             CASE WHEN t.typdefault IS NOT NULL THEN ' DEFAULT ' || t.typdefault ELSE '' END,
             CASE WHEN t.typnotnull THEN ' NOT NULL' ELSE '' END,
             COALESCE((SELECT string_agg(format(' CONSTRAINT %I %s', co.conname, pg_get_constraintdef(co.oid)), '' ORDER BY co.oid)
                       FROM pg_constraint co WHERE co.contypid = t.oid AND co.contype = 'c'), ''))
           ELSE format('CREATE TYPE %s AS (%s);', t.oid::regtype,
             (SELECT string_agg(format('%I %s', a.attname, format_type(a.atttypid, a.atttypmod)), ', ' ORDER BY a.attnum)
              FROM pg_attribute a WHERE a.attrelid = t.typrelid AND a.attnum > 0 AND NOT a.attisdropped))
         END
         FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace
         WHERE n.nspname = ANY($1)
           AND (t.typtype IN ('e','d') OR (t.typtype = 'c' AND (SELECT relkind FROM pg_class WHERE oid = t.typrelid) = 'c'))
           AND {}
         ORDER BY CASE t.typtype WHEN 'e' THEN 0 WHEN 'd' THEN 1 ELSE 2 END, t.oid",
        not_ext("pg_type", "t.oid")
    )
}

struct Seq {
    create: String,
    setval: Option<String>,
    owned_by: Option<String>,
}

/// Standalone and serial sequences; identity sequences come with their column.
async fn sequences(c: &mut PgConnection, schemas: &[String], oids: &[i64]) -> Result<Vec<Seq>> {
    let rows: Vec<(String, Option<String>, Option<String>, Option<i64>)> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT format('CREATE SEQUENCE %s AS %s INCREMENT BY %s MINVALUE %s MAXVALUE %s START WITH %s CACHE %s%s;',
                       c.oid::regclass, format_type(s.seqtypid, NULL), s.seqincrement, s.seqmin, s.seqmax, s.seqstart,
                       s.seqcache, CASE WHEN s.seqcycle THEN ' CYCLE' ELSE '' END),
                CASE WHEN pg_sequence_last_value(c.oid) IS NOT NULL
                     THEN format('SELECT pg_catalog.setval(%L, %s, true);', c.oid::regclass::text, pg_sequence_last_value(c.oid)) END,
                (SELECT format('ALTER SEQUENCE %s OWNED BY %s.%I;', c.oid::regclass, d.refobjid::regclass, a.attname)
                 FROM pg_depend d JOIN pg_attribute a ON a.attrelid = d.refobjid AND a.attnum = d.refobjsubid
                 WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.deptype = 'a' AND d.refclassid = 'pg_class'::regclass),
                (SELECT d.refobjid::int8 FROM pg_depend d
                 WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.deptype = 'a' AND d.refclassid = 'pg_class'::regclass)
         FROM pg_sequence s JOIN pg_class c ON c.oid = s.seqrelid JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = ANY($1) AND NOT EXISTS
           (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.deptype IN ('i','e'))
         ORDER BY c.oid"
    )))
    .bind(schemas)
    .fetch_all(&mut *c)
    .await
    .map_err(err)?;
    Ok(rows
        .into_iter()
        .map(|(create, setval, owned_by, owner)| Seq {
            create,
            setval,
            owned_by: owned_by.filter(|_| owner.is_some_and(|o| oids.contains(&o))),
        })
        .collect())
}

const IDENTITY_SETVAL: &str = "
    SELECT format('SELECT pg_catalog.setval(pg_catalog.pg_get_serial_sequence(%L, %L), %s, true);',
                  a.attrelid::regclass::text, a.attname, v)
    FROM pg_attribute a,
         LATERAL (SELECT pg_sequence_last_value(pg_get_serial_sequence(a.attrelid::regclass::text, a.attname)::regclass) AS v) l
    WHERE a.attrelid::int8 = ANY($1) AND a.attidentity <> '' AND NOT a.attisdropped AND v IS NOT NULL
    ORDER BY a.attrelid, a.attnum";

async fn create_table(c: &mut PgConnection, r: &Rel, rels: &[Rel]) -> Result<String> {
    let unlogged = if r.unlogged { "UNLOGGED " } else { "" };
    let partition_by: String = if r.kind == "p" {
        sqlx::query_scalar("SELECT ' PARTITION BY ' || pg_get_partkeydef($1::int8::oid)").bind(r.oid).fetch_one(&mut *c).await.map_err(err)?
    } else {
        String::new()
    };
    if let Some(parent) = r.parent.and_then(|p| rels.iter().find(|x| x.oid == p)) {
        let bound: String = sqlx::query_scalar("SELECT pg_get_expr(relpartbound, oid) FROM pg_class WHERE oid = $1::int8::oid")
            .bind(r.oid)
            .fetch_one(&mut *c)
            .await
            .map_err(err)?;
        return Ok(format!("CREATE {unlogged}TABLE {} PARTITION OF {} {bound}{partition_by};\n", r.qname, parent.qname));
    }
    let cols: Vec<String> = sqlx::query_scalar(
        "SELECT format('%I %s', a.attname, format_type(a.atttypid, a.atttypmod))
             || CASE WHEN a.attcollation <> t.typcollation AND a.attcollation <> 0
                     THEN (SELECT format(' COLLATE %I.%I', cn.nspname, co.collname) FROM pg_collation co
                           JOIN pg_namespace cn ON cn.oid = co.collnamespace WHERE co.oid = a.attcollation) ELSE '' END
             || CASE WHEN a.attgenerated = 's' THEN ' GENERATED ALWAYS AS (' || pg_get_expr(d.adbin, d.adrelid) || ') STORED'
                     WHEN a.attgenerated = 'v' THEN ' GENERATED ALWAYS AS (' || pg_get_expr(d.adbin, d.adrelid) || ')'
                     WHEN a.attidentity IN ('a','d') THEN
                       ' GENERATED ' || CASE a.attidentity WHEN 'a' THEN 'ALWAYS' ELSE 'BY DEFAULT' END || ' AS IDENTITY'
                       || COALESCE((SELECT format(' (INCREMENT BY %s MINVALUE %s MAXVALUE %s START WITH %s CACHE %s%s)',
                                                  s.seqincrement, s.seqmin, s.seqmax, s.seqstart, s.seqcache,
                                                  CASE WHEN s.seqcycle THEN ' CYCLE' ELSE '' END)
                                    FROM pg_sequence s
                                    WHERE s.seqrelid = pg_get_serial_sequence(a.attrelid::regclass::text, a.attname)::regclass), '')
                     WHEN d.adbin IS NOT NULL THEN ' DEFAULT ' || pg_get_expr(d.adbin, d.adrelid) ELSE '' END
             || CASE WHEN a.attnotnull THEN ' NOT NULL' ELSE '' END
         FROM pg_attribute a JOIN pg_type t ON t.oid = a.atttypid
         LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
         WHERE a.attrelid = $1::int8::oid AND a.attnum > 0 AND NOT a.attisdropped
         ORDER BY a.attnum",
    )
    .bind(r.oid)
    .fetch_all(&mut *c)
    .await
    .map_err(err)?;
    Ok(format!("CREATE {unlogged}TABLE {} (\n    {}\n){partition_by};\n", r.qname, cols.join(",\n    ")))
}

async fn copy_out(c: &mut PgConnection, r: &Rel, out: &mut Output, job: &Job) -> Result<()> {
    let cols: Option<String> = sqlx::query_scalar(
        "SELECT string_agg(quote_ident(attname), ', ' ORDER BY attnum) FROM pg_attribute
         WHERE attrelid = $1::int8::oid AND attnum > 0 AND NOT attisdropped AND attgenerated = ''",
    )
    .bind(r.oid)
    .fetch_one(&mut *c)
    .await
    .map_err(err)?;
    let Some(cols) = cols else { return Ok(()) };
    out.put(&format!("COPY {} ({cols}) FROM stdin;\n", r.qname))?;
    {
        let mut stream = c.copy_out_raw(&format!("COPY {} ({cols}) TO STDOUT", r.qname)).await.map_err(err)?;
        while let Some(chunk) = stream.try_next().await.map_err(err)? {
            job.check()?;
            out.put(std::str::from_utf8(&chunk).map_err(|e| e.to_string())?)?;
        }
    }
    out.put("\\.\n\n")
}

/// Indexes that are not behind a constraint and not a partition's copy of a parent index.
async fn indexes(c: &mut PgConnection, oids: &[i64]) -> Result<Vec<String>> {
    let defs: Vec<String> = sqlx::query_scalar(
        "SELECT pg_get_indexdef(i.indexrelid) || ';' FROM pg_index i
         WHERE i.indrelid::int8 = ANY($1)
           AND NOT EXISTS (SELECT 1 FROM pg_constraint co WHERE co.conrelid = i.indrelid AND co.conindid = i.indexrelid AND co.contype IN ('p','u','x'))
           AND NOT EXISTS (SELECT 1 FROM pg_inherits h WHERE h.inhrelid = i.indexrelid)
         ORDER BY i.indexrelid",
    )
    .bind(oids)
    .fetch_all(&mut *c)
    .await
    .map_err(err)?;
    // A partitioned table's index is shown as `ON ONLY`; without ONLY it is built on every partition too.
    Ok(defs.into_iter().map(|d| d.replacen(" ON ONLY ", " ON ", 1)).collect())
}

async fn views(c: &mut PgConnection, rels: &[Rel]) -> Result<Vec<String>> {
    let view_oids: Vec<i64> = rels.iter().filter(|r| matches!(r.kind.as_str(), "v" | "m")).map(|r| r.oid).collect();
    let deps: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT DISTINCT r.ev_class::int8, d.refobjid::int8 FROM pg_rewrite r
         JOIN pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = r.oid AND d.refclassid = 'pg_class'::regclass
         WHERE r.ev_class::int8 = ANY($1) AND d.refobjid <> r.ev_class",
    )
    .bind(&view_oids)
    .fetch_all(&mut *c)
    .await
    .map_err(err)?;
    let mut out = Vec::new();
    for oid in topo(&view_oids, &deps) {
        out.push(
            sqlx::query_scalar(
                "SELECT CASE c.relkind
                   WHEN 'v' THEN format('CREATE VIEW %s%s AS %s;', c.oid::regclass,
                     CASE WHEN c.reloptions IS NOT NULL THEN ' WITH (' || array_to_string(c.reloptions, ', ') || ')' ELSE '' END,
                     rtrim(pg_get_viewdef(c.oid), E'; \\n'))
                   ELSE format('CREATE MATERIALIZED VIEW %s AS %s WITH NO DATA;', c.oid::regclass, rtrim(pg_get_viewdef(c.oid), E'; \\n'))
                 END FROM pg_class c WHERE c.oid = $1::int8::oid",
            )
            .bind(oid)
            .fetch_one(&mut *c)
            .await
            .map_err(err)?,
        );
    }
    Ok(out)
}

const COMMENTS: &str = "
    SELECT format('COMMENT ON %s %s IS %L;', CASE c.relkind WHEN 'v' THEN 'VIEW' WHEN 'm' THEN 'MATERIALIZED VIEW' ELSE 'TABLE' END,
                  c.oid::regclass, d.description)
    FROM pg_description d JOIN pg_class c ON c.oid = d.objoid
    WHERE d.classoid = 'pg_class'::regclass AND d.objsubid = 0 AND c.oid::int8 = ANY($1)
    UNION ALL
    SELECT format('COMMENT ON COLUMN %s.%I IS %L;', c.oid::regclass, a.attname, d.description)
    FROM pg_description d JOIN pg_class c ON c.oid = d.objoid JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = d.objsubid
    WHERE d.classoid = 'pg_class'::regclass AND d.objsubid > 0 AND c.oid::int8 = ANY($1)";

/// Object kinds this dump does not write, counted so the user is told instead of losing them silently.
fn skipped_sql() -> String {
    format!(
        "SELECT 'row-level security policies', count(*) FROM pg_policy p WHERE p.polrelid::int8 = ANY($2)
         UNION ALL SELECT 'tables with row-level security enabled', count(*) FROM pg_class c WHERE c.oid::int8 = ANY($2) AND c.relrowsecurity
         UNION ALL SELECT 'rules', count(*) FROM pg_rewrite r WHERE r.ev_class::int8 = ANY($2) AND r.rulename <> '_RETURN'
         UNION ALL SELECT 'table inheritance links', count(*) FROM pg_inherits h JOIN pg_class c ON c.oid = h.inhrelid
                   WHERE h.inhrelid::int8 = ANY($2) AND NOT c.relispartition
         UNION ALL SELECT 'aggregate functions', count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
                   WHERE n.nspname = ANY($1) AND p.prokind = 'a' AND {}
         UNION ALL SELECT 'range or other custom types', count(*) FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace
                   WHERE n.nspname = ANY($1) AND t.typtype IN ('r','m') AND {}",
        not_ext("pg_proc", "p.oid"),
        not_ext("pg_type", "t.oid")
    )
}
