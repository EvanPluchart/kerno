-- Kerno test fixture: SQL Server sample data (K88). Deterministic: no
-- NEWID(), no clock. Each table is filled only while it is empty: running
-- the file again changes nothing.
USE kerno;
GO
SET ANSI_NULLS ON;
SET QUOTED_IDENTIFIER ON;
SET ANSI_PADDING ON;
SET ANSI_WARNINGS ON;
SET ARITHABORT ON;
SET CONCAT_NULL_YIELDS_NULL ON;
SET NUMERIC_ROUNDABORT OFF;
SET NOCOUNT ON;
GO

IF NOT EXISTS (SELECT 1 FROM shop.categories)
BEGIN
    SET IDENTITY_INSERT shop.categories ON;
    INSERT INTO shop.categories (id, parent_id, name, slug) VALUES
        (1, NULL, N'Coffee', 'coffee'),
        (2, NULL, N'Tea', 'tea'),
        (3, NULL, N'Equipment', 'equipment'),
        (4, 1, N'Single origin', 'coffee-single-origin'),
        (5, 1, N'Blends', 'coffee-blends'),
        (6, 2, N'Green tea', 'tea-green'),
        (7, 2, N'Black tea', 'tea-black'),
        (8, 3, N'Grinders', 'equipment-grinders'),
        (9, 3, N'Brewers', 'equipment-brewers'),
        (10, 3, N'Accessories', 'equipment-accessories');
    SET IDENTITY_INSERT shop.categories OFF;
END;
GO

-- 1 to n, for the generated rows below.
CREATE OR ALTER FUNCTION dbo.kerno_numbers (@n int)
RETURNS TABLE
AS
RETURN
    SELECT TOP (@n) CAST(ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS int) AS g
    FROM sys.all_columns a CROSS JOIN sys.all_columns b CROSS JOIN sys.all_columns c;
GO

IF NOT EXISTS (SELECT 1 FROM shop.customers)
INSERT INTO shop.customers (email, full_name, phone, is_active, tags, preferences, created_at, updated_at)
SELECT CONCAT(N'customer', g, N'@example.com'),
       CONCAT(CHOOSE(1 + g % 10, N'Ada', N'Grace', N'Linus', N'Margaret', N'Dennis', N'Barbara', N'Ken', N'Radia', N'Edsger', N'Frances'),
              N' ',
              CHOOSE(1 + (g / 10) % 10, N'Lovelace', N'Hopper', N'Torvalds', N'Hamilton', N'Ritchie', N'Liskov', N'Thompson', N'Perlman', N'Dijkstra', N'Allen')),
       CASE WHEN g % 7 = 0 THEN NULL ELSE CONCAT('+33 6 ', RIGHT(CONCAT('00000000', g * 7919 % 100000000), 8)) END,
       CASE WHEN g % 13 = 0 THEN 0 ELSE 1 END,
       CHOOSE(1 + g % 4, N'["vip","newsletter"]', N'["newsletter"]', N'[]', N'["wholesale"]'),
       CONCAT(N'{"language":"', CHOOSE(1 + g % 4, N'en', N'fr', N'de', N'es'),
              N'","marketing":', CASE WHEN g % 3 = 0 THEN N'true' ELSE N'false' END, N'}'),
       DATEADD(hour, g, CAST('2023-01-01 08:00:00 +00:00' AS datetimeoffset(3))),
       DATEADD(hour, g, CAST('2023-01-01 08:00:00 +00:00' AS datetimeoffset(3)))
FROM dbo.kerno_numbers(500)
ORDER BY g;
GO

IF NOT EXISTS (SELECT 1 FROM shop.products)
INSERT INTO shop.products (public_id, category_id, sku, name, description, price, stock, weight_kg, attributes, released_on, discontinued)
SELECT CAST(HASHBYTES('MD5', CONCAT('product-', g)) AS uniqueidentifier),
       4 + g % 7,
       CONCAT('SKU-', RIGHT(CONCAT('00000', g), 5)),
       CONCAT(CHOOSE(1 + g % 10, N'Ethiopia Guji', N'Colombia Huila', N'Kenya AA', N'House Blend', N'Sencha', N'Assam', N'Burr Grinder', N'Pour-over Kit', N'Paper Filters', N'Gooseneck Kettle'), N' #', g),
       CASE WHEN g % 9 = 0 THEN NULL ELSE CONCAT(N'Batch ', g, N'.', NCHAR(10), N'Roasted to order, shipped within two days.') END,
       CAST(4.5 + (g * 37 % 9000) / 100.0 AS decimal(10, 2)),
       g * 11 % 250,
       CASE WHEN g % 6 = 0 THEN NULL ELSE CAST(0.25 + (g % 20) * 0.05 AS real) END,
       CONCAT(N'{"origin":"', CHOOSE(1 + g % 6, N'ET', N'CO', N'KE', N'BR', N'JP', N'IN'), N'","organic":', CASE WHEN g % 2 = 0 THEN N'true' ELSE N'false' END, N'}'),
       CASE WHEN g % 5 = 0 THEN NULL ELSE DATEADD(day, g, CAST('2022-01-01' AS date)) END,
       CASE WHEN g % 17 = 0 THEN 1 ELSE 0 END
FROM dbo.kerno_numbers(200)
ORDER BY g;
GO

IF NOT EXISTS (SELECT 1 FROM shop.orders)
INSERT INTO shop.orders (customer_id, status, placed_at, shipped_at, total, currency, notes)
SELECT 1 + g % 500,
       CHOOSE(1 + g % 6, 'pending', 'paid', 'shipped', 'delivered', 'cancelled', 'refunded'),
       DATEADD(minute, g * 37, CAST('2023-02-01 10:00:00 +00:00' AS datetimeoffset(3))),
       CASE WHEN g % 6 IN (2, 3) THEN DATEADD(minute, g * 37 + 1440, CAST('2023-02-01 10:00:00' AS datetime2(0))) END,
       CAST((g * 53 % 20000) / 100.0 AS decimal(12, 2)),
       CASE WHEN g % 10 = 0 THEN 'USD' ELSE 'EUR' END,
       CASE WHEN g % 11 = 0 THEN CONCAT(N'Leave at the door, order ', g) END
FROM dbo.kerno_numbers(5000)
ORDER BY g;
GO

IF NOT EXISTS (SELECT 1 FROM shop.order_items)
INSERT INTO shop.order_items (order_id, line_no, product_id, quantity, unit_price)
SELECT o.g, l.g, 1 + (o.g * 7 + l.g * 13) % 200, 1 + (o.g + l.g) % 4,
       CAST(4.5 + ((1 + (o.g * 7 + l.g * 13) % 200) * 37 % 9000) / 100.0 AS decimal(10, 2))
FROM dbo.kerno_numbers(5000) o
CROSS JOIN dbo.kerno_numbers(4) l
WHERE l.g <= 1 + o.g % 4
ORDER BY o.g, l.g;
GO

IF NOT EXISTS (SELECT 1 FROM shop.reviews)
INSERT INTO shop.reviews (product_id, customer_id, rating, title, body, created_at)
SELECT 1 + g % 200, 1 + (g * 3) % 500, 1 + g % 5,
       CASE WHEN g % 4 = 0 THEN NULL ELSE CONCAT(N'Review ', g) END,
       CASE WHEN g % 3 = 0 THEN NULL ELSE N'Would buy again.' END,
       DATEADD(hour, g, CAST('2023-03-01 12:00:00 +00:00' AS datetimeoffset(3)))
FROM dbo.kerno_numbers(800)
WHERE g <= 800
ORDER BY g;
GO

IF NOT EXISTS (SELECT 1 FROM shop.audit_log)
INSERT INTO shop.audit_log (happened_at, actor, action, payload)
SELECT DATEADD(second, g * 61, CAST('2023-01-15 00:00:00' AS datetime2(3))),
       CHOOSE(1 + g % 3, N'kerno', N'support', N'batch'),
       CHOOSE(1 + g % 4, N'login', N'order_status', N'refund', N'export'),
       CASE WHEN g % 5 = 0 THEN NULL ELSE CONCAT(N'{"n":', g, N'}') END
FROM dbo.kerno_numbers(300)
ORDER BY g;
GO

IF NOT EXISTS (SELECT 1 FROM analytics.events)
INSERT INTO analytics.events (customer_id, event_type, properties, occurred_at)
SELECT CASE WHEN g % 9 = 0 THEN NULL ELSE 1 + g % 500 END,
       CHOOSE(1 + g % 5, 'page_view', 'add_to_cart', 'checkout', 'search', 'signup'),
       CONCAT(N'{"page":"/p/', g % 200, N'"}'),
       DATEADD(second, g * 13, CAST('2023-04-01 00:00:00 +00:00' AS datetimeoffset(3)))
FROM dbo.kerno_numbers(20000)
ORDER BY g;
GO

-- Every common type: one row of values, one of NULLs, one of edge values.
IF NOT EXISTS (SELECT 1 FROM dbo.all_types)
BEGIN
    INSERT INTO dbo.all_types (id, c_bit, c_tinyint, c_smallint, c_int, c_bigint, c_decimal, c_numeric,
        c_money, c_smallmoney, c_real, c_float, c_char, c_varchar, c_varchar_max, c_nchar, c_nvarchar,
        c_nvarchar_max, c_text, c_ntext, c_binary, c_varbinary, c_varbinary_max, c_image, c_date, c_time,
        c_time3, c_datetime, c_datetime2, c_smalldatetime, c_datetimeoffset, c_uniqueidentifier, c_xml,
        c_sql_variant, c_hierarchyid, c_geometry, c_geography)
    VALUES (1, 1, 255, -32768, 2147483647, 9223372036854775807, 12345678901234.123456, 42,
        12345.6789, -214748.3648, 1.5, 3.141592653589793, 'abc', 'varchar text', REPLICATE(CAST('x' AS varchar(max)), 9000),
        N'é', N'nvarchar ☃', N'long ' + REPLICATE(CAST(N'é' AS nvarchar(max)), 5000), 'old text', N'old ntext é',
        0xDEADBEEF, 0x00FF10, 0x0102030405, 0x89504E47, '2023-01-31', '13:45:30.1234567', '23:59:59.999',
        '2023-01-31 13:45:30.997', '2023-01-31 13:45:30.1234567', '2023-01-31 13:45:00',
        '2023-01-31 13:45:30.1234567 +01:00', 'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11',
        N'<order id="1"><item>coffee</item></order>', CAST(42 AS int), CAST('/1/2/' AS hierarchyid),
        geometry::STGeomFromText('POINT (1 2)', 0), geography::STGeomFromText('POINT (2.35 48.85)', 4326));
    INSERT INTO dbo.all_types (id) VALUES (2);
    INSERT INTO dbo.all_types (id, c_bit, c_tinyint, c_smallint, c_int, c_bigint, c_decimal, c_numeric,
        c_real, c_float, c_varchar, c_nvarchar, c_varbinary, c_date, c_time, c_datetime, c_datetime2,
        c_datetimeoffset, c_sql_variant)
    VALUES (3, 0, 0, 32767, -2147483648, -9223372036854775808, -0.000001, 0, -1.5, 1e-300, '', N'',
        0x, '0001-01-01', '00:00:00', '1753-01-01 00:00:00', '9999-12-31 23:59:59.9999999',
        '2023-06-01 00:30:00 -05:30', CAST(N'variant text' AS nvarchar(20)));
END;
GO

DROP FUNCTION dbo.kerno_numbers;
GO
