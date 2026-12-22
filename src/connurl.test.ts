import assert from "node:assert/strict";
import { test } from "node:test";
import { splitUrl, withUser } from "./connurl.ts";

test("moves the username and password out of the URL", () => {
  assert.deepEqual(splitUrl("postgres://bob:p%40ss@db:5432/app?sslmode=require"), {
    url: "postgres://db:5432/app?sslmode=require",
    user: "bob",
    password: "p@ss",
  });
  assert.deepEqual(splitUrl("mysql://root@db/shop"), { url: "mysql://db/shop", user: "root", password: undefined });
  // Characters people forget to escape.
  assert.equal(splitUrl("postgres://bob:p@s:s@db/app").password, "p@s:s");
  assert.equal(splitUrl("postgres://bob:100%@db/app").password, "100%");
});

test("leaves a URL without credentials alone", () => {
  for (const url of ["", "postgres://", "postgres://db:5432/app", "postgres://db/app?options=a@b", "/tmp/a@b.db"]) {
    assert.deepEqual(splitUrl(url), { url });
  }
});

test("puts the username back, escaped", () => {
  assert.equal(withUser("postgres://db/app", "me@corp"), "postgres://me%40corp@db/app");
  assert.equal(withUser("postgres://db/app", "$&"), "postgres://%24%26@db/app");
  assert.equal(withUser("postgres://db/app", ""), "postgres://db/app");
  const { url, user } = splitUrl("postgres://bob@db:5432/app");
  assert.equal(withUser(url, user!), "postgres://bob@db:5432/app");
});
