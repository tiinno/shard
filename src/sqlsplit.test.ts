// Run with: pnpm test  (node --test, type stripping)
import { test } from "node:test";
import assert from "node:assert/strict";
import { leavesTransactionOpen, splitStatements, statementAt, transactionControl } from "./sqlsplit.ts";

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

test("finds statements that control the transaction themselves", () => {
  assert.equal(transactionControl("UPDATE t SET a = 1; -- done\nCOMMIT;"), "COMMIT");
  assert.equal(transactionControl("/* x */ begin"), "BEGIN");
  assert.equal(transactionControl("ROLLBACK"), "ROLLBACK");
  assert.equal(transactionControl("rollback to savepoint s1"), null);
  assert.equal(transactionControl("SELECT 'commit'; SELECT ending FROM t"), null);
  assert.equal(transactionControl("START TRANSACTION"), "START");
});

test("finds scripts that leave a transaction open", () => {
  assert.equal(leavesTransactionOpen("BEGIN; UPDATE t SET a = 1;"), true);
  assert.equal(leavesTransactionOpen("start transaction"), true);
  assert.equal(leavesTransactionOpen("BEGIN; UPDATE t SET a = 1; COMMIT;"), false);
  assert.equal(leavesTransactionOpen("UPDATE t SET a = 1"), false);
  assert.equal(leavesTransactionOpen("CREATE FUNCTION f() RETURNS int AS $$ BEGIN RETURN 1; END $$ LANGUAGE plpgsql"), false);
});

test("keeps trigger and routine bodies whole", () => {
  const trigger = "CREATE TRIGGER tr AFTER INSERT ON t BEGIN\n  UPDATE u SET n = CASE WHEN 1 THEN 2 END;\n  DELETE FROM v;\nEND;";
  assert.deepEqual(splitStatements(`${trigger}\nSELECT 2;`).map((s) => s.text), [trigger, "SELECT 2;"]);
  assert.equal(statementAt(trigger, 50)?.text, trigger);
  assert.equal(transactionControl(trigger), null);
  const proc = "CREATE PROCEDURE p() BEGIN\n  IF 1 THEN SELECT 1; END IF;\n  WHILE 0 DO SELECT 2; END WHILE;\nEND";
  assert.deepEqual(splitStatements(`${proc};\nSELECT 3`).map((s) => s.text), [`${proc};`, "SELECT 3"]);
  const atomic = "CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; END";
  assert.deepEqual(splitStatements(`${atomic}; SELECT 2;`).map((s) => s.text), [`${atomic};`, "SELECT 2;"]);
});
