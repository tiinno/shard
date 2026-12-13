// Run with: pnpm test  (node --test, type stripping)
import { test } from "node:test";
import assert from "node:assert/strict";
import { splitStatements, statementAt } from "./sqlsplit.ts";

test("splits on top-level semicolons only", () => {
  const sql = `SELECT 'a;b', "x;y" FROM t; -- c;d
SELECT 2 /* e;f */;
CREATE FUNCTION f() RETURNS int AS $$ BEGIN; RETURN 1; END $$ LANGUAGE plpgsql;
SELECT 'it''s;ok'`;
  assert.deepEqual(
    splitStatements(sql).map((s) => s.text),
    [
      `SELECT 'a;b', "x;y" FROM t;`,
      `-- c;d\nSELECT 2 /* e;f */;`,
      `CREATE FUNCTION f() RETURNS int AS $$ BEGIN; RETURN 1; END $$ LANGUAGE plpgsql;`,
      `SELECT 'it''s;ok'`,
    ],
  );
});

test("picks the statement under or just before the cursor", () => {
  const sql = "SELECT 1;\n\nSELECT 2;\n";
  assert.equal(statementAt(sql, 3)?.text, "SELECT 1;");
  assert.equal(statementAt(sql, 9)?.text, "SELECT 1;"); // right after the ;
  assert.equal(statementAt(sql, 13)?.text, "SELECT 2;");
  assert.equal(statementAt(sql, sql.length)?.text, "SELECT 2;");
  assert.equal(statementAt("", 0), null);
});

test("spans map back to the source text", () => {
  const sql = "  select 1 ;  select 2";
  for (const s of splitStatements(sql)) assert.equal(sql.slice(s.from, s.to), s.text);
});
