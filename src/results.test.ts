import assert from "node:assert/strict";
import { test } from "node:test";
import { addPage, type ResultSet } from "./results.ts";

const page = (set: number | null, columns: string[], rows: string[][], truncated = false) => ({
  set,
  columns: columns.map((name) => ({ name, type_name: "" })),
  rows,
  truncated,
  more: true,
  done: false,
  rows_affected: 0,
});

test("pages build up one result per statement, in statement order", () => {
  const sets: ResultSet[] = [];
  assert.equal(addPage(sets, page(null, [], [])), undefined);
  addPage(sets, page(1, [], [])); // an empty result: its header comes last
  addPage(sets, page(3, ["n"], [["1"], ["2"]]));
  const last = addPage(sets, page(3, ["n"], [["3"]], true));
  addPage(sets, page(3, ["n"], []));
  addPage(sets, page(0, ["w"], []));
  addPage(sets, page(1, ["a", "b"], []));
  assert.equal(last, sets[2]);
  assert.deepEqual(
    sets.map((s) => [s.set, s.columns.map((c) => c.name).join(), s.rows.length, s.truncated]),
    [
      [0, "w", 0, false],
      [1, "a,b", 0, false],
      [3, "n", 3, true],
    ],
  );
});
