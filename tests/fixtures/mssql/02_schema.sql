-- Kerno test fixture: SQL Server sample schema (K88), the shape of
-- tests/fixtures/postgres: a small shop (schema `shop`), an analytics schema
-- and a table holding one column per common type. Every object is made only
-- when it is missing (views, functions, procedures and triggers with CREATE
-- OR ALTER, to the same text): running the file again changes nothing.
USE kerno;
GO
-- What an indexed view and a filtered index need, at creation and at every
-- write of their tables (what the drivers' sessions have too).
SET ANSI_NULLS ON;
SET QUOTED_IDENTIFIER ON;
SET ANSI_PADDING ON;
SET ANSI_WARNINGS ON;
SET ARITHABORT ON;
SET CONCAT_NULL_YIELDS_NULL ON;
SET NUMERIC_ROUNDABORT OFF;
GO
IF SCHEMA_ID(N'shop') IS NULL EXEC (N'CREATE SCHEMA shop');
GO
IF SCHEMA_ID(N'analytics') IS NULL EXEC (N'CREATE SCHEMA analytics');
GO
IF NOT EXISTS (SELECT 1 FROM sys.extended_properties WHERE class = 3 AND major_id = SCHEMA_ID(N'shop'))
    EXEC sys.sp_addextendedproperty N'MS_Description', N'Orders, customers and the product catalogue',
        N'SCHEMA', N'shop';
GO

-- Types and a sequence --------------------------------------------------------

IF TYPE_ID(N'shop.email') IS NULL CREATE TYPE shop.email FROM nvarchar(320) NOT NULL;
GO
IF TYPE_ID(N'shop.order_lines') IS NULL
    CREATE TYPE shop.order_lines AS TABLE (product_id bigint NOT NULL, quantity int NOT NULL);
GO
IF OBJECT_ID(N'shop.invoice_number_seq', N'SO') IS NULL
    CREATE SEQUENCE shop.invoice_number_seq AS bigint START WITH 1000 INCREMENT BY 1;
GO

-- Tables ----------------------------------------------------------------------

IF OBJECT_ID(N'shop.customers', N'U') IS NULL
CREATE TABLE shop.customers (
    id          bigint IDENTITY(1, 1) NOT NULL CONSTRAINT customers_pkey PRIMARY KEY,
    email       shop.email,
    full_name   nvarchar(200) NOT NULL,
    phone       varchar(32) NULL,
    is_active   bit NOT NULL CONSTRAINT customers_is_active_df DEFAULT 1,
    tags        nvarchar(max) NOT NULL CONSTRAINT customers_tags_df DEFAULT N'[]',
    preferences nvarchar(max) NOT NULL CONSTRAINT customers_preferences_df DEFAULT N'{}'
                CONSTRAINT customers_preferences_json CHECK (ISJSON(preferences) = 1),
    created_at  datetimeoffset(3) NOT NULL CONSTRAINT customers_created_at_df DEFAULT SYSDATETIMEOFFSET(),
    updated_at  datetimeoffset(3) NOT NULL CONSTRAINT customers_updated_at_df DEFAULT SYSDATETIMEOFFSET(),
    CONSTRAINT customers_email_key UNIQUE (email)
);
GO
IF NOT EXISTS (SELECT 1 FROM sys.extended_properties WHERE major_id = OBJECT_ID(N'shop.customers') AND minor_id = 0)
    EXEC sys.sp_addextendedproperty N'MS_Description', N'People who can place orders',
        N'SCHEMA', N'shop', N'TABLE', N'customers';
GO
IF NOT EXISTS (SELECT 1 FROM sys.extended_properties WHERE major_id = OBJECT_ID(N'shop.customers') AND minor_id > 0)
    EXEC sys.sp_addextendedproperty N'MS_Description', N'Free-form labels used by support',
        N'SCHEMA', N'shop', N'TABLE', N'customers', N'COLUMN', N'tags';
GO

IF OBJECT_ID(N'shop.categories', N'U') IS NULL
CREATE TABLE shop.categories (
    id        int IDENTITY(1, 1) NOT NULL CONSTRAINT categories_pkey PRIMARY KEY,
    parent_id int NULL CONSTRAINT categories_parent_fkey REFERENCES shop.categories (id),
    name      nvarchar(100) NOT NULL,
    slug      varchar(100) NOT NULL CONSTRAINT categories_slug_key UNIQUE
);
GO

IF OBJECT_ID(N'shop.products', N'U') IS NULL
CREATE TABLE shop.products (
    id           bigint IDENTITY(1, 1) NOT NULL CONSTRAINT products_pkey PRIMARY KEY,
    public_id    uniqueidentifier NOT NULL CONSTRAINT products_public_id_df DEFAULT NEWID(),
    category_id  int NOT NULL CONSTRAINT products_category_fkey REFERENCES shop.categories (id),
    sku          varchar(32) NOT NULL,
    name         nvarchar(200) NOT NULL,
    description  nvarchar(max) NULL,
    price        decimal(10, 2) NOT NULL CONSTRAINT products_price_check CHECK (price >= 0),
    stock        int NOT NULL CONSTRAINT products_stock_df DEFAULT 0,
    weight_kg    real NULL,
    attributes   nvarchar(max) NOT NULL CONSTRAINT products_attributes_df DEFAULT N'{}',
    released_on  date NULL,
    discontinued bit NOT NULL CONSTRAINT products_discontinued_df DEFAULT 0,
    CONSTRAINT products_sku_key UNIQUE (sku),
    CONSTRAINT products_stock_check CHECK (stock >= 0)
);
GO
IF INDEXPROPERTY(OBJECT_ID(N'shop.products'), N'products_category_idx', N'IndexID') IS NULL
    CREATE INDEX products_category_idx ON shop.products (category_id);
GO
-- A filtered index, the shape of PostgreSQL's partial one.
IF INDEXPROPERTY(OBJECT_ID(N'shop.products'), N'products_active_price_idx', N'IndexID') IS NULL
    CREATE INDEX products_active_price_idx ON shop.products (price DESC) WHERE discontinued = 0;
GO

IF OBJECT_ID(N'shop.orders', N'U') IS NULL
CREATE TABLE shop.orders (
    id             bigint IDENTITY(1, 1) NOT NULL CONSTRAINT orders_pkey PRIMARY KEY,
    customer_id    bigint NOT NULL CONSTRAINT orders_customer_fkey REFERENCES shop.customers (id),
    status         varchar(16) NOT NULL CONSTRAINT orders_status_df DEFAULT 'pending'
                   CONSTRAINT orders_status_check
                   CHECK (status IN ('pending', 'paid', 'shipped', 'delivered', 'cancelled', 'refunded')),
    invoice_number bigint NULL,
    placed_at      datetimeoffset(3) NOT NULL,
    shipped_at     datetime2(0) NULL,
    total          decimal(12, 2) NOT NULL CONSTRAINT orders_total_df DEFAULT 0,
    currency       char(3) NOT NULL CONSTRAINT orders_currency_df DEFAULT 'EUR',
    notes          nvarchar(max) NULL,
    -- What an edit checks it read (optimistic concurrency, K88 S3).
    row_version    rowversion NOT NULL
);
GO
-- NEXT VALUE FOR is refused inside an IF: the default is added by EXEC.
IF OBJECT_ID(N'shop.orders_invoice_df', N'D') IS NULL
    EXEC (N'ALTER TABLE shop.orders ADD CONSTRAINT orders_invoice_df
        DEFAULT (NEXT VALUE FOR shop.invoice_number_seq) FOR invoice_number');
GO
IF INDEXPROPERTY(OBJECT_ID(N'shop.orders'), N'orders_customer_idx', N'IndexID') IS NULL
    CREATE INDEX orders_customer_idx ON shop.orders (customer_id);
GO
IF INDEXPROPERTY(OBJECT_ID(N'shop.orders'), N'orders_status_placed_idx', N'IndexID') IS NULL
    CREATE INDEX orders_status_placed_idx ON shop.orders (status, placed_at DESC);
GO

IF OBJECT_ID(N'shop.order_items', N'U') IS NULL
CREATE TABLE shop.order_items (
    order_id   bigint NOT NULL CONSTRAINT order_items_order_fkey REFERENCES shop.orders (id) ON DELETE CASCADE,
    line_no    smallint NOT NULL,
    product_id bigint NOT NULL CONSTRAINT order_items_product_fkey REFERENCES shop.products (id),
    quantity   int NOT NULL CONSTRAINT order_items_quantity_check CHECK (quantity > 0),
    unit_price decimal(10, 2) NOT NULL,
    CONSTRAINT order_items_pkey PRIMARY KEY (order_id, line_no)
);
GO
IF INDEXPROPERTY(OBJECT_ID(N'shop.order_items'), N'order_items_product_idx', N'IndexID') IS NULL
    CREATE INDEX order_items_product_idx ON shop.order_items (product_id);
GO

IF OBJECT_ID(N'shop.reviews', N'U') IS NULL
CREATE TABLE shop.reviews (
    id          bigint IDENTITY(1, 1) NOT NULL CONSTRAINT reviews_pkey PRIMARY KEY,
    product_id  bigint NOT NULL CONSTRAINT reviews_product_fkey REFERENCES shop.products (id) ON DELETE CASCADE,
    customer_id bigint NOT NULL CONSTRAINT reviews_customer_fkey REFERENCES shop.customers (id),
    rating      tinyint NOT NULL CONSTRAINT reviews_rating_check CHECK (rating BETWEEN 1 AND 5),
    title       nvarchar(200) NULL,
    body        nvarchar(max) NULL,
    created_at  datetimeoffset(3) NOT NULL,
    CONSTRAINT reviews_once_per_customer UNIQUE (product_id, customer_id)
);
GO

-- No primary key and no unique index on purpose: the data view must open
-- this table read-only and say why.
IF OBJECT_ID(N'shop.audit_log', N'U') IS NULL
CREATE TABLE shop.audit_log (
    happened_at datetime2(3) NOT NULL,
    actor       nvarchar(128) NOT NULL,
    action      nvarchar(64) NOT NULL,
    payload     nvarchar(max) NULL
);
GO

IF OBJECT_ID(N'analytics.events', N'U') IS NULL
CREATE TABLE analytics.events (
    id          bigint IDENTITY(1, 1) NOT NULL CONSTRAINT events_pkey PRIMARY KEY,
    customer_id bigint NULL CONSTRAINT events_customer_fkey REFERENCES shop.customers (id) ON DELETE SET NULL,
    event_type  varchar(64) NOT NULL,
    properties  nvarchar(max) NOT NULL CONSTRAINT events_properties_df DEFAULT N'{}',
    occurred_at datetimeoffset(3) NOT NULL
);
GO
IF INDEXPROPERTY(OBJECT_ID(N'analytics.events'), N'events_type_time_idx', N'IndexID') IS NULL
    CREATE INDEX events_type_time_idx ON analytics.events (event_type, occurred_at);
GO

-- One column per common type --------------------------------------------------

IF OBJECT_ID(N'dbo.all_types', N'U') IS NULL
CREATE TABLE dbo.all_types (
    id                 int NOT NULL CONSTRAINT all_types_pkey PRIMARY KEY,
    c_bit              bit,
    c_tinyint          tinyint,
    c_smallint         smallint,
    c_int              int,
    c_bigint           bigint,
    c_decimal          decimal(20, 6),
    c_numeric          numeric(10, 0),
    c_money            money,
    c_smallmoney       smallmoney,
    c_real             real,
    c_float            float,
    c_char             char(5),
    c_varchar          varchar(50),
    c_varchar_max      varchar(max),
    c_nchar            nchar(5),
    c_nvarchar         nvarchar(50),
    c_nvarchar_max     nvarchar(max),
    c_text             text,
    c_ntext            ntext,
    c_binary           binary(4),
    c_varbinary        varbinary(16),
    c_varbinary_max    varbinary(max),
    c_image            image,
    c_date             date,
    c_time             time(7),
    c_time3            time(3),
    c_datetime         datetime,
    c_datetime2        datetime2(7),
    c_smalldatetime    smalldatetime,
    c_datetimeoffset   datetimeoffset(7),
    c_uniqueidentifier uniqueidentifier,
    c_xml              xml,
    c_sql_variant      sql_variant,
    c_hierarchyid      hierarchyid,
    c_geometry         geometry,
    c_geography        geography,
    c_rowversion       rowversion
);
GO

-- Views -----------------------------------------------------------------------

CREATE OR ALTER VIEW shop.order_totals AS
SELECT o.id AS order_id,
       o.customer_id,
       o.status,
       o.placed_at,
       COUNT(i.line_no) AS line_count,
       CAST(COALESCE(SUM(i.quantity * i.unit_price), 0) AS decimal(12, 2)) AS computed_total
FROM shop.orders o
LEFT JOIN shop.order_items i ON i.order_id = o.id
GROUP BY o.id, o.customer_id, o.status, o.placed_at;
GO
IF NOT EXISTS (SELECT 1 FROM sys.extended_properties WHERE major_id = OBJECT_ID(N'shop.order_totals'))
    EXEC sys.sp_addextendedproperty N'MS_Description', N'Order totals recomputed from the lines',
        N'SCHEMA', N'shop', N'VIEW', N'order_totals';
GO

-- An indexed view, SQL Server's materialized one (schema-bound, inner join,
-- COUNT_BIG(*), a unique clustered index).
IF OBJECT_ID(N'shop.product_sales', N'V') IS NULL
    EXEC (N'CREATE VIEW shop.product_sales WITH SCHEMABINDING AS
SELECT p.id AS product_id,
       p.sku,
       SUM(i.quantity) AS units_sold,
       SUM(i.quantity * i.unit_price) AS revenue,
       COUNT_BIG(*) AS line_count
FROM shop.products p
JOIN shop.order_items i ON i.product_id = p.id
GROUP BY p.id, p.sku');
GO
IF INDEXPROPERTY(OBJECT_ID(N'shop.product_sales'), N'product_sales_product_idx', N'IndexID') IS NULL
    CREATE UNIQUE CLUSTERED INDEX product_sales_product_idx ON shop.product_sales (product_id);
GO

-- A synonym.
IF OBJECT_ID(N'shop.clients', N'SN') IS NULL CREATE SYNONYM shop.clients FOR shop.customers;
GO

-- Functions, procedures, triggers ----------------------------------------------

CREATE OR ALTER FUNCTION shop.customer_lifetime_value (@customer_id bigint)
RETURNS decimal(14, 2)
AS
BEGIN
    RETURN (
        SELECT COALESCE(SUM(total), 0)
        FROM shop.orders
        WHERE customer_id = @customer_id
          AND status IN ('paid', 'shipped', 'delivered')
    );
END;
GO

CREATE OR ALTER FUNCTION shop.orders_of (@customer_id bigint)
RETURNS TABLE
AS
RETURN SELECT id, status, placed_at, total FROM shop.orders WHERE customer_id = @customer_id;
GO

CREATE OR ALTER PROCEDURE shop.cancel_stale_orders @older_than_days int
AS
BEGIN
    SET NOCOUNT ON;
    UPDATE shop.orders
    SET status = 'cancelled'
    WHERE status = 'pending'
      AND placed_at < DATEADD(day, -@older_than_days, SYSDATETIMEOFFSET());
END;
GO

-- Messages on the side (PRINT, RAISERROR below severity 11) and a wait.
CREATE OR ALTER PROCEDURE shop.slow_notice @seconds int
AS
BEGIN
    DECLARE @delay char(8) = CONVERT(char(8), DATEADD(second, @seconds, 0), 108);
    PRINT N'sleeping for ' + CAST(@seconds AS nvarchar(10)) + N' s';
    WAITFOR DELAY @delay;
    RAISERROR (N'slept for %d s', 10, 1, @seconds) WITH NOWAIT;
    SELECT N'done' AS outcome;
END;
GO

CREATE OR ALTER TRIGGER shop.customers_set_updated_at ON shop.customers
AFTER UPDATE
AS
BEGIN
    SET NOCOUNT ON;
    IF UPDATE(updated_at) RETURN;
    UPDATE c SET updated_at = SYSDATETIMEOFFSET()
    FROM shop.customers c JOIN inserted i ON i.id = c.id;
END;
GO

CREATE OR ALTER TRIGGER shop.orders_log_status ON shop.orders
AFTER UPDATE
AS
BEGIN
    SET NOCOUNT ON;
    IF NOT UPDATE(status) RETURN;
    INSERT INTO shop.audit_log (happened_at, actor, action, payload)
    SELECT SYSDATETIME(), ORIGINAL_LOGIN(), N'order_status',
           (SELECT i.id AS order_id, d.status AS [from], i.status AS [to] FOR JSON PATH, WITHOUT_ARRAY_WRAPPER)
    FROM inserted i JOIN deleted d ON d.id = i.id
    WHERE i.status <> d.status;
END;
GO
