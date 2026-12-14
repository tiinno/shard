-- Round-trip fixture for the Postgres dump test; runs in a throwaway database.
CREATE EXTENSION IF NOT EXISTS pgcrypto;
CREATE SCHEMA "Sales Dept";
CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy');
CREATE DOMAIN posint AS integer CHECK (VALUE > 0);
CREATE SEQUENCE ticket_seq START 100 INCREMENT 5;

CREATE FUNCTION add_one(i integer) RETURNS integer LANGUAGE sql IMMUTABLE AS $$ SELECT i + 1; $$;
CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS $body$
BEGIN
  NEW.updated := now(); -- a ; inside the body
  RETURN NEW;
END;
$body$;

CREATE TABLE "Sales Dept"."Customer" (
  id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  "Name" text NOT NULL,
  email text UNIQUE,
  best_order bigint,
  mood mood DEFAULT 'ok',
  qty posint,
  ticket integer DEFAULT nextval('ticket_seq'),
  updated timestamptz,
  CHECK (length("Name") > 0)
);
CREATE TABLE orders (
  id bigserial PRIMARY KEY,
  customer_id integer NOT NULL REFERENCES "Sales Dept"."Customer"(id) ON DELETE CASCADE,
  amount numeric(12,2) NOT NULL,
  doubled numeric GENERATED ALWAYS AS (amount * 2) STORED,
  tags text[],
  meta jsonb,
  blob bytea,
  at timestamptz DEFAULT now(),
  note text
);
ALTER TABLE "Sales Dept"."Customer" ADD CONSTRAINT best_order_fk FOREIGN KEY (best_order) REFERENCES orders(id) DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX orders_big ON orders (amount) WHERE amount > 100;
CREATE INDEX orders_meta ON orders USING gin (meta);
CREATE TRIGGER customer_touch BEFORE UPDATE ON "Sales Dept"."Customer" FOR EACH ROW EXECUTE FUNCTION touch();
CREATE VIEW big_orders AS SELECT * FROM orders WHERE amount > 100;
CREATE VIEW big_order_names AS SELECT c."Name", b.amount FROM big_orders b JOIN "Sales Dept"."Customer" c ON c.id = b.customer_id;
COMMENT ON TABLE orders IS 'customer orders';

INSERT INTO "Sales Dept"."Customer" ("Name", email, mood, qty) VALUES
  ('Ann', 'ann@x.test', 'happy', 3), ('Bob "B"', NULL, 'sad', NULL), (E'Tab\there\nnew line', 'c@x.test', NULL, 1);
INSERT INTO orders (customer_id, amount, tags, meta, blob, note) VALUES
  (1, 150.50, '{a,"b c"}', '{"k": [1, 2, {"x": null}]}', '\x00ff10', E'back\\slash'),
  (2, 9.99, NULL, NULL, NULL, 'ไทย ✓'),
  (3, 1000, '{}', '{}', '', NULL);
UPDATE "Sales Dept"."Customer" SET best_order = 1 WHERE id = 1;
SELECT setval('ticket_seq', 500);

CREATE TABLE events (id bigint, at date NOT NULL, kind text) PARTITION BY RANGE (at);
CREATE TABLE events_2025 PARTITION OF events FOR VALUES FROM ('2025-01-01') TO ('2026-01-01');
CREATE TABLE events_2026 PARTITION OF events FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
ALTER TABLE events ADD PRIMARY KEY (id, at);
CREATE INDEX events_kind ON events (kind);
INSERT INTO events VALUES (1, '2025-05-01', 'a'), (2, '2026-02-02', 'b');
CREATE MATERIALIZED VIEW order_totals AS SELECT customer_id, sum(amount) AS total FROM orders GROUP BY 1;
CREATE UNIQUE INDEX order_totals_pk ON order_totals (customer_id);
CREATE FUNCTION orders_of(cid integer) RETURNS SETOF orders LANGUAGE sql STABLE AS $$ SELECT * FROM orders WHERE customer_id = cid $$;
CREATE FUNCTION total_of(cid integer) RETURNS numeric LANGUAGE sql STABLE
BEGIN ATOMIC
  SELECT sum(amount) FROM public.orders WHERE customer_id = cid;
END;
