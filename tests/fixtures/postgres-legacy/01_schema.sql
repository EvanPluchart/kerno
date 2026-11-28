-- Kerno test fixture for the legacy PostgreSQL servers (K84): 9.1 to 9.6.
-- The names of tests/fixtures/postgres with what a 9.1 server has; what
-- came later (json and ranges in 9.2, materialized views in 9.3, jsonb in
-- 9.4) is created in DO blocks, on the servers that have it.
-- Deterministic: no random(), no now() in the data.

CREATE EXTENSION IF NOT EXISTS pg_trgm;
CREATE EXTENSION IF NOT EXISTS hstore;

CREATE ROLE kerno_app NOLOGIN;
CREATE ROLE kerno_readonly LOGIN PASSWORD 'kerno_ro_pw';
CREATE ROLE kerno_cert LOGIN;
-- Signed in by the "password" and "trust" lines of 00_tls.sh.
CREATE ROLE kerno_plain LOGIN PASSWORD 'kerno_plain_pw';
CREATE ROLE kerno_trust LOGIN;
GRANT kerno_app TO kerno_readonly;

CREATE SCHEMA shop;
CREATE SCHEMA analytics;
COMMENT ON SCHEMA shop IS 'Orders, customers and the product catalogue';

-- Types ---------------------------------------------------------------------

CREATE TYPE shop.order_status AS ENUM ('pending', 'paid', 'shipped', 'delivered', 'cancelled', 'refunded');
CREATE TYPE shop.address AS (street text, city text, postal_code text, country char(2));
CREATE DOMAIN shop.email AS text CHECK (VALUE ~ '^[^@\s]+@[^@\s]+$');
CREATE SEQUENCE shop.invoice_number_seq START 1000 INCREMENT 1;

-- Tables: serial keys (identity columns came with 10) ------------------------

CREATE TABLE shop.customers (
    id               bigserial PRIMARY KEY,
    email            shop.email NOT NULL,
    full_name        text NOT NULL,
    phone            varchar(32),
    is_active        boolean NOT NULL DEFAULT true,
    tags             text[] NOT NULL DEFAULT '{}',
    shipping_address shop.address,
    created_at       timestamptz NOT NULL DEFAULT now(),
    updated_at       timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT customers_email_key UNIQUE (email)
);
COMMENT ON TABLE shop.customers IS 'People who can place orders';
COMMENT ON COLUMN shop.customers.tags IS 'Free-form labels used by support';

CREATE TABLE shop.categories (
    id        serial PRIMARY KEY,
    parent_id integer REFERENCES shop.categories (id) ON DELETE SET NULL,
    name      text NOT NULL,
    slug      text NOT NULL UNIQUE
);

CREATE TABLE shop.products (
    id          bigserial PRIMARY KEY,
    public_id   uuid NOT NULL,
    category_id integer NOT NULL REFERENCES shop.categories (id),
    sku         varchar(32) NOT NULL,
    name        text NOT NULL,
    description text,
    price       numeric(10, 2) NOT NULL CHECK (price >= 0),
    stock       integer NOT NULL DEFAULT 0,
    weight_kg   real,
    tags        text[] NOT NULL DEFAULT '{}',
    released_on date,
    discontinued boolean NOT NULL DEFAULT false,
    CONSTRAINT products_sku_key UNIQUE (sku),
    CONSTRAINT products_stock_check CHECK (stock >= 0)
);
CREATE INDEX products_category_idx ON shop.products (category_id);
CREATE INDEX products_name_trgm_idx ON shop.products USING gin (name gin_trgm_ops);
CREATE INDEX products_active_price_idx ON shop.products (price DESC) WHERE NOT discontinued;

CREATE TABLE shop.orders (
    id             bigserial PRIMARY KEY,
    customer_id    bigint NOT NULL REFERENCES shop.customers (id) ON DELETE RESTRICT,
    status         shop.order_status NOT NULL DEFAULT 'pending',
    invoice_number bigint DEFAULT nextval('shop.invoice_number_seq'),
    placed_at      timestamptz NOT NULL,
    shipped_at     timestamp,
    total          numeric(12, 2) NOT NULL DEFAULT 0,
    currency       char(3) NOT NULL DEFAULT 'EUR',
    notes          text
);
CREATE INDEX orders_customer_idx ON shop.orders (customer_id);
CREATE INDEX orders_status_placed_idx ON shop.orders (status, placed_at DESC);

CREATE TABLE shop.order_items (
    order_id   bigint NOT NULL REFERENCES shop.orders (id) ON DELETE CASCADE,
    line_no    smallint NOT NULL,
    product_id bigint NOT NULL REFERENCES shop.products (id),
    quantity   integer NOT NULL CHECK (quantity > 0),
    unit_price numeric(10, 2) NOT NULL,
    PRIMARY KEY (order_id, line_no)
);
CREATE INDEX order_items_product_idx ON shop.order_items (product_id);

-- No primary key and no unique index on purpose.
CREATE TABLE shop.audit_log (
    happened_at timestamptz NOT NULL,
    actor       text NOT NULL,
    action      text NOT NULL,
    payload     text
);

-- An unlogged table (9.1).
CREATE UNLOGGED TABLE analytics.events (
    id          bigserial PRIMARY KEY,
    customer_id bigint REFERENCES shop.customers (id) ON DELETE SET NULL,
    event_type  text NOT NULL,
    occurred_at timestamptz NOT NULL
);
CREATE INDEX events_type_time_idx ON analytics.events (event_type, occurred_at);

-- One column per type a 9.1 server has; the later ones are added below.

CREATE TYPE public.mood AS ENUM ('sad', 'ok', 'happy');

CREATE TABLE public.all_types (
    id            integer PRIMARY KEY,
    c_smallint    smallint,
    c_integer     integer,
    c_bigint      bigint,
    c_numeric     numeric(20, 6),
    c_numeric_any numeric,
    c_real        real,
    c_double      double precision,
    c_money       money,
    c_boolean     boolean,
    c_char        char(5),
    c_varchar     varchar(50),
    c_text        text,
    c_bytea       bytea,
    c_date        date,
    c_time        time,
    c_timetz      timetz,
    c_timestamp   timestamp,
    c_timestamptz timestamptz,
    c_interval    interval,
    c_uuid        uuid,
    c_xml         xml,
    c_inet        inet,
    c_cidr        cidr,
    c_macaddr     macaddr,
    c_int_array   integer[],
    c_text_array  text[],
    c_num_array   numeric[],
    c_point       point,
    c_bit         bit(8),
    c_varbit      varbit(16),
    c_tsvector    tsvector,
    c_enum        public.mood,
    c_composite   shop.address,
    c_hstore      hstore,
    c_oid         oid,
    c_name        name
);

-- json and the range types: 9.2.
DO $$
BEGIN
    IF current_setting('server_version_num')::int >= 90200 THEN
        EXECUTE 'ALTER TABLE public.all_types ADD COLUMN c_json json, '
             || 'ADD COLUMN c_int4range int4range, ADD COLUMN c_tstzrange tstzrange, '
             || 'ADD COLUMN c_daterange daterange';
    END IF;
    IF current_setting('server_version_num')::int >= 90400 THEN
        EXECUTE 'ALTER TABLE public.all_types ADD COLUMN c_jsonb jsonb';
    END IF;
END
$$;

-- Views ---------------------------------------------------------------------

CREATE VIEW shop.order_totals AS
SELECT o.id AS order_id,
       o.customer_id,
       o.status,
       o.placed_at,
       count(i.line_no) AS line_count,
       coalesce(sum(i.quantity * i.unit_price), 0)::numeric(12, 2) AS computed_total
FROM shop.orders o
LEFT JOIN shop.order_items i ON i.order_id = o.id
GROUP BY o.id, o.customer_id, o.status, o.placed_at;
COMMENT ON VIEW shop.order_totals IS 'Order totals recomputed from the lines';

-- Materialized views: 9.3.
DO $$
BEGIN
    IF current_setting('server_version_num')::int >= 90300 THEN
        EXECUTE 'CREATE MATERIALIZED VIEW shop.product_sales AS '
             || 'SELECT p.id AS product_id, p.sku, p.name, '
             || 'coalesce(sum(i.quantity), 0)::bigint AS units_sold '
             || 'FROM shop.products p LEFT JOIN shop.order_items i ON i.product_id = p.id '
             || 'GROUP BY p.id, p.sku, p.name WITH NO DATA';
        EXECUTE 'CREATE UNIQUE INDEX product_sales_product_idx ON shop.product_sales (product_id)';
    END IF;
END
$$;

-- Functions and triggers (procedures came with 11) ----------------------------

CREATE FUNCTION shop.customer_lifetime_value(p_customer_id bigint)
RETURNS numeric
LANGUAGE sql
STABLE
AS $$
    SELECT coalesce(sum(total), 0)
    FROM shop.orders
    WHERE customer_id = $1 -- by name from 9.2
      AND status IN ('paid', 'shipped', 'delivered');
$$;
COMMENT ON FUNCTION shop.customer_lifetime_value(bigint) IS 'Sum of the paid orders of a customer';

CREATE FUNCTION shop.set_updated_at()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    NEW.updated_at := now();
    RETURN NEW;
END;
$$;

CREATE FUNCTION shop.log_order_status()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF NEW.status IS DISTINCT FROM OLD.status THEN
        INSERT INTO shop.audit_log (happened_at, actor, action, payload)
        VALUES (now(), current_user, 'order_status',
                'order ' || NEW.id || ': ' || OLD.status || ' -> ' || NEW.status);
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION shop.slow_notice(p_seconds double precision)
RETURNS text
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE NOTICE 'sleeping for % s', p_seconds;
    PERFORM pg_sleep(p_seconds);
    RAISE WARNING 'slept for % s', p_seconds;
    RETURN 'done';
END;
$$;

-- An aggregate, listed as one (prokind came with 11).
CREATE AGGREGATE shop.text_concat(text) (SFUNC = textcat, STYPE = text, INITCOND = '');

CREATE TRIGGER customers_set_updated_at
    BEFORE UPDATE ON shop.customers
    FOR EACH ROW EXECUTE PROCEDURE shop.set_updated_at();

CREATE TRIGGER orders_log_status
    AFTER UPDATE OF status ON shop.orders
    FOR EACH ROW EXECUTE PROCEDURE shop.log_order_status();

-- Grants (read by the roles/grants view) -------------------------------------

GRANT USAGE ON SCHEMA shop, analytics TO kerno_app;
GRANT SELECT ON ALL TABLES IN SCHEMA shop TO kerno_app;
GRANT SELECT, INSERT ON shop.audit_log TO kerno_readonly;
