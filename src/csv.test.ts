import { test } from "node:test";
import assert from "node:assert/strict";
import { toCsv } from "./csv.ts";

test("quotes only what needs quoting and keeps NULL apart from empty", () => {
  const csv = toCsv(["id", "note"], [["1", 'say "hi", ok'], ["2", null], ["3", ""], ["4", "a\nb"], ["5", " pad"]]);
  assert.equal(csv, 'id,note\r\n1,"say ""hi"", ok"\r\n2,\r\n3,""\r\n4,"a\nb"\r\n5," pad"\r\n');
});
