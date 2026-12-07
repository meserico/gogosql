#!/usr/bin/env python3
"""Writes the sample "shop" database for every engine of the development environment.

The same rows go into every engine, so a query can be compared across them; only the DDL and the
spelling of literals differ. The data is deterministic: two runs produce the same scripts.

The rows are chosen to exercise the client rather than to look realistic: names with apostrophes
and accents, a note holding a Windows path, text in Japanese and an emoji, line breaks and tabs
inside values, LIKE wildcards, NULLs in every nullable column, binary and JSON values, a composite
key, a computed column, identity columns, a self-referencing foreign key, and one table large
enough to hit the row cap.

Usage: generate.py <output directory>
"""

import datetime as dt
import json
import random
import sys
import unicodedata
from decimal import Decimal
from pathlib import Path

rng = random.Random(20260911)

FIRST_NAMES = [
    "Mario", "Giulia", "Luca", "Sofia", "José", "Zoë", "François", "Jürgen", "Siobhán", "Ōta",
    "Anaïs", "Björn", "Chloé", "Dmitrij", "Émile", "Fátima", "Marco", "Elena", "Paolo", "Chiara",
]
LAST_NAMES = [
    "Rossi", "Bianchi", "O'Brien", "Müller", "Núñez", "García", "Dubois", "Schmidt", "Kowalski",
    "Nakamura", "Ferrari", "Romano", "Esposito", "D'Angelo", "Van der Berg", "Łukasiewicz",
]
CITIES = [
    ("Roma", "IT"), ("Milano", "IT"), ("Napoli", "IT"), ("Madrid", "ES"), ("Paris", "FR"),
    ("Berlin", "DE"), ("München", "DE"), ("Zürich", "CH"), ("東京", "JP"), ("São Paulo", "BR"),
    ("New York", "US"),
]
NOTES = [
    "Pagamento anticipato — cliente storico",
    "Export in C:\\temp\\export\\ ogni lunedì",
    "Preferisce il \"caffè\" 'forte'",
    "🚀 early adopter",
    "Prima riga\nSeconda riga",
    "Colonna A\tColonna B",
    "Sconto 100% su articoli_speciali",
    "東京の顧客",
]
STATUSES = ["new", "paid", "paid", "shipped", "shipped", "delivered", "delivered", "delivered", "cancelled"]
EVENT_KINDS = ["login", "logout", "view", "purchase", "error"]

CATEGORIES = [
    (1, "Hardware", None), (2, "Software", None), (3, "Accessori", None),
    (4, "Laptop", 1), (5, "Monitor", 1), (6, "Periferiche", 1),
    (7, "Licenze", 2), (8, "Cavi e adattatori", 3),
]
PRODUCT_NAMES = {
    4: ['Laptop Pro 14"', 'Laptop Air 13"', "Ultrabook X1", 'Workstation 16"'],
    5: ['Monitor 27" 4K', 'Monitor 24" IPS', "Monitor curvo 34\"", "Monitor portatile"],
    6: ["Tastiera meccanica", "Mouse wireless", "Webcam HD", "Cuffie con microfono"],
    7: ["Licenza Office (1 anno)", "Antivirus Plus", "Suite grafica", "Backup cloud 1 TB"],
    8: ["Cavo USB-C 2 m", "Adattatore HDMI/DP", "Hub USB 7 porte", "Prolunga 5 m"],
}
DESCRIPTIONS = [
    "Garanzia 24 mesi.",
    "Disponibile in più colori; spedizione in 48 h.",
    "Prodotto ricondizionato — come nuovo.",
    "Compatibile con Windows, macOS & Linux.",
    "Include cavo di alimentazione\ne manuale d'uso.",
]
WAREHOUSES = [(1, "Magazzino Nord", "Milano"), (2, "Almacén Central", "Madrid"), (3, "Entrepôt Sud", "Marseille")]

EVENT_COUNT = 100_000


def slug(text):
    ascii_text = unicodedata.normalize("NFKD", text).encode("ascii", "ignore").decode().lower()
    return "".join(ch for ch in ascii_text if ch.isalnum())


def money(low, high):
    return Decimal(rng.randint(low * 100, high * 100)) / 100


def random_date(start, end):
    return start + dt.timedelta(days=rng.randint(0, (end - start).days))


def build_data():
    customers = []
    for index in range(1, 201):
        first, last = rng.choice(FIRST_NAMES), rng.choice(LAST_NAMES)
        city, country = rng.choice(CITIES) if rng.random() > 0.1 else (None, None)
        customers.append((
            index, first, last, f"{slug(first)}.{slug(last)}{index}@example.com", city, country,
            None if rng.random() < 0.1 else random_date(dt.date(1950, 1, 1), dt.date(2005, 12, 31)),
            rng.random() < 0.85,
            None if rng.random() < 0.15 else money(10, 40_000),
            NOTES[(index // 7) % len(NOTES)] if index % 7 == 0 else None,
            dt.datetime(2020, 1, 1) + dt.timedelta(seconds=rng.randint(0, 5 * 365 * 86_400)),
        ))

    products = []
    for index in range(1, 61):
        category = rng.choice(list(PRODUCT_NAMES))
        attributes = None
        if category in (4, 5, 6) and rng.random() < 0.7:
            attributes = json.dumps(
                {"colore": rng.choice(["nero", "argento", "bianco"]), "garanzia_mesi": rng.choice([12, 24, 36]),
                 "tag": rng.sample(["ufficio", "casa", "gaming", "scuola"], 2)},
                ensure_ascii=False)
        products.append((
            index, f"SKU-{index:05d}", f"{rng.choice(PRODUCT_NAMES[category])} · mod. {index}", category,
            money(5, 3000), rng.randint(0, 500),
            None if category == 7 else Decimal(rng.randint(50, 5000)) / 1000,
            rng.random() < 0.1,
            None if rng.random() < 0.3 else rng.choice(DESCRIPTIONS),
            attributes,
            bytes(rng.randrange(256) for _ in range(16)) if index % 3 == 0 else None,
        ))

    orders, items = [], []
    prices = {product[0]: product[4] for product in products}
    for index in range(1, 2001):
        order_date = random_date(dt.date(2023, 1, 1), dt.date(2025, 12, 31))
        status = rng.choice(STATUSES)
        shipped_at = None
        if status in ("shipped", "delivered"):
            shipped_at = dt.datetime.combine(order_date, dt.time(rng.randint(8, 19), rng.randint(0, 59))) \
                + dt.timedelta(days=rng.randint(1, 5))
        orders.append((index, rng.randint(1, 200), order_date, status, shipped_at))

        for line, product in enumerate(rng.sample(range(1, 61), rng.randint(1, 5)), start=1):
            price = prices[product]
            if rng.random() < 0.2:
                price = (price * Decimal("0.9")).quantize(Decimal("0.01"))
            items.append((index, line, product, rng.randint(1, 10), price))

    return customers, products, orders, items


class Dialect:
    """How one engine spells literals and batches inserts."""

    rows_per_insert = 200

    def text(self, value):
        return "'" + value.replace("'", "''") + "'"

    def boolean(self, value):
        return "TRUE" if value else "FALSE"

    def date(self, value):
        return f"DATE '{value.isoformat()}'"

    def timestamp(self, value):
        return f"TIMESTAMP '{value.isoformat(sep=' ')}'"

    def binary(self, value):
        raise NotImplementedError

    def literal(self, value):
        if value is None:
            return "NULL"
        if isinstance(value, bool):
            return self.boolean(value)
        if isinstance(value, (int, Decimal)):
            return str(value)
        if isinstance(value, dt.datetime):
            return self.timestamp(value)
        if isinstance(value, dt.date):
            return self.date(value)
        if isinstance(value, bytes):
            return self.binary(value)
        return self.text(value)

    def inserts(self, table, columns, rows):
        head = f"INSERT INTO {table} ({', '.join(columns)}) VALUES"
        statements = []
        for start in range(0, len(rows), self.rows_per_insert):
            chunk = rows[start:start + self.rows_per_insert]
            values = ",\n".join("(" + ", ".join(self.literal(v) for v in row) + ")" for row in chunk)
            statements.append(f"{head}\n{values};")
        return statements


class PostgreSql(Dialect):
    def binary(self, value):
        return f"'\\x{value.hex()}'::bytea"


class MySql(Dialect):
    def text(self, value):
        # A backslash escapes the next character in a MySQL string, so it is doubled.
        return "'" + value.replace("\\", "\\\\").replace("'", "''") + "'"

    def binary(self, value):
        return f"X'{value.hex()}'"


class SqlServer(Dialect):
    def text(self, value):
        return "N'" + value.replace("'", "''") + "'"

    def boolean(self, value):
        return "1" if value else "0"

    def date(self, value):
        return f"'{value.isoformat()}'"

    def timestamp(self, value):
        return f"'{value.isoformat()}'"

    def binary(self, value):
        return f"0x{value.hex()}"

    def inserts(self, table, columns, rows):
        return [statement + "\nGO" for statement in super().inserts(table, columns, rows)]


class Oracle(Dialect):
    def boolean(self, value):
        return "1" if value else "0"

    def binary(self, value):
        return f"HEXTORAW('{value.hex()}')"

    def inserts(self, table, columns, rows):
        # One row per statement: Oracle's command-line client caps the length of a line, and a
        # row per line keeps every statement well under it.
        head = f"INSERT INTO {table} ({', '.join(columns)}) VALUES"
        return [f"{head} (" + ", ".join(self.literal(v) for v in row) + ");" for row in rows]


CUSTOMER_COLUMNS = ["id", "first_name", "last_name", "email", "city", "country", "birth_date",
                    "is_active", "credit_limit", "notes", "created_at"]
PRODUCT_COLUMNS = ["id", "sku", "name", "category_id", "price", "stock", "weight_kg", "discontinued",
                   "description", "attributes", "thumbnail"]
ORDER_COLUMNS = ["id", "customer_id", "order_date", "status", "shipped_at"]
ITEM_COLUMNS = ["order_id", "line_no", "product_id", "quantity", "unit_price"]


def data_statements(dialect, data, identity_insert=None):
    customers, products, orders, items = data
    wrap = identity_insert or (lambda table, statements: statements)
    return [
        *dialect.inserts("categories", ["id", "name", "parent_id"], CATEGORIES),
        *wrap("customers", dialect.inserts("customers", CUSTOMER_COLUMNS, customers)),
        *dialect.inserts("products", PRODUCT_COLUMNS, products),
        *wrap("orders", dialect.inserts("orders", ORDER_COLUMNS, orders)),
        *dialect.inserts("order_items", ITEM_COLUMNS, items),
    ]


def postgresql(data):
    d = PostgreSql()
    return "\n\n".join([
        """\\set ON_ERROR_STOP on
SET client_encoding = 'UTF8';
SET client_min_messages = warning;

DROP VIEW IF EXISTS v_order_totals;
DROP FUNCTION IF EXISTS top_customers(integer);
DROP FUNCTION IF EXISTS customer_order_count(integer);
DROP TABLE IF EXISTS order_items, orders, products, categories, customers, events CASCADE;
DROP SCHEMA IF EXISTS inventory CASCADE;

CREATE TABLE categories (
    id integer PRIMARY KEY,
    name varchar(60) NOT NULL,
    parent_id integer,
    CONSTRAINT fk_categories_parent FOREIGN KEY (parent_id) REFERENCES categories (id)
);

CREATE TABLE customers (
    id integer GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    first_name varchar(50) NOT NULL,
    last_name varchar(80) NOT NULL,
    email varchar(120) NOT NULL UNIQUE,
    city varchar(80),
    country char(2),
    birth_date date,
    is_active boolean NOT NULL DEFAULT true,
    credit_limit numeric(12, 2),
    notes text,
    created_at timestamp NOT NULL DEFAULT now()
);
COMMENT ON TABLE customers IS 'Clienti del negozio di esempio';
COMMENT ON COLUMN customers.credit_limit IS 'Fido in euro; NULL se non concesso';

CREATE TABLE products (
    id integer PRIMARY KEY,
    sku varchar(20) NOT NULL UNIQUE,
    name varchar(120) NOT NULL,
    category_id integer NOT NULL,
    price numeric(10, 2) NOT NULL CHECK (price >= 0),
    stock integer NOT NULL DEFAULT 0,
    weight_kg numeric(8, 3),
    discontinued boolean NOT NULL DEFAULT false,
    description text,
    attributes jsonb,
    thumbnail bytea,
    CONSTRAINT fk_products_category FOREIGN KEY (category_id) REFERENCES categories (id)
);

CREATE TABLE orders (
    id integer GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    customer_id integer NOT NULL,
    order_date date NOT NULL,
    status varchar(20) NOT NULL,
    shipped_at timestamp,
    CONSTRAINT fk_orders_customer FOREIGN KEY (customer_id) REFERENCES customers (id)
);

CREATE TABLE order_items (
    order_id integer NOT NULL,
    line_no integer NOT NULL,
    product_id integer NOT NULL,
    quantity integer NOT NULL CHECK (quantity > 0),
    unit_price numeric(10, 2) NOT NULL,
    line_total numeric(12, 2) GENERATED ALWAYS AS (quantity * unit_price) STORED,
    PRIMARY KEY (order_id, line_no),
    CONSTRAINT fk_items_order FOREIGN KEY (order_id) REFERENCES orders (id),
    CONSTRAINT fk_items_product FOREIGN KEY (product_id) REFERENCES products (id)
);

CREATE TABLE events (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    occurred_at timestamp NOT NULL,
    kind varchar(20) NOT NULL,
    payload varchar(200)
);

CREATE INDEX ix_orders_customer ON orders (customer_id);
CREATE INDEX ix_products_category ON products (category_id);
CREATE INDEX ix_events_occurred ON events (occurred_at);

CREATE SCHEMA inventory;
CREATE TABLE inventory.warehouses (
    id integer PRIMARY KEY,
    name varchar(80) NOT NULL,
    city varchar(80) NOT NULL
);""",
        "BEGIN;",
        *data_statements(d, data),
        *d.inserts("inventory.warehouses", ["id", "name", "city"], WAREHOUSES),
        f"""INSERT INTO events (occurred_at, kind, payload)
SELECT TIMESTAMP '2025-01-01 00:00:00' + g * INTERVAL '5 minutes',
       (ARRAY['login', 'logout', 'view', 'purchase', 'error'])[1 + g % 5],
       'event #' || g
FROM generate_series(1, {EVENT_COUNT}) AS g;""",
        "SELECT setval(pg_get_serial_sequence('customers', 'id'), max(id)) FROM customers;",
        "SELECT setval(pg_get_serial_sequence('orders', 'id'), max(id)) FROM orders;",
        "COMMIT;",
        """CREATE VIEW v_order_totals AS
SELECT o.id AS order_id, c.first_name || ' ' || c.last_name AS customer, o.order_date, o.status,
       count(*) AS item_count, sum(i.line_total) AS total
FROM orders o
JOIN customers c ON c.id = o.customer_id
JOIN order_items i ON i.order_id = o.id
GROUP BY o.id, c.first_name, c.last_name, o.order_date, o.status;

CREATE FUNCTION customer_order_count(p_customer_id integer) RETURNS integer
LANGUAGE sql STABLE AS $$
    SELECT count(*)::integer FROM orders WHERE customer_id = p_customer_id
$$;

CREATE FUNCTION top_customers(p_limit integer)
RETURNS TABLE (customer_id integer, customer text, order_count bigint)
LANGUAGE sql STABLE AS $$
    SELECT c.id, c.first_name || ' ' || c.last_name, count(o.id)
    FROM customers c
    JOIN orders o ON o.customer_id = c.id
    GROUP BY c.id
    ORDER BY 3 DESC, 1
    LIMIT p_limit
$$;

ANALYZE;""",
    ]) + "\n"


MYSQL_DDL = """SET NAMES utf8mb4;
SET FOREIGN_KEY_CHECKS = 0;
DROP VIEW IF EXISTS v_order_totals;
DROP PROCEDURE IF EXISTS top_customers;
DROP FUNCTION IF EXISTS customer_order_count;
DROP TABLE IF EXISTS order_items, orders, products, categories, customers, events{extra_drop};
SET FOREIGN_KEY_CHECKS = 1;

CREATE TABLE categories (
    id INT PRIMARY KEY,
    name VARCHAR(60) NOT NULL,
    parent_id INT,
    CONSTRAINT fk_categories_parent FOREIGN KEY (parent_id) REFERENCES categories (id)
) DEFAULT CHARSET = utf8mb4;

CREATE TABLE customers (
    id INT AUTO_INCREMENT PRIMARY KEY,
    first_name VARCHAR(50) NOT NULL,
    last_name VARCHAR(80) NOT NULL,
    email VARCHAR(120) NOT NULL UNIQUE,
    city VARCHAR(80),
    country CHAR(2),
    birth_date DATE,
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    credit_limit DECIMAL(12, 2) COMMENT 'Fido in euro; NULL se non concesso',
    notes TEXT,
    created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
) DEFAULT CHARSET = utf8mb4 COMMENT = 'Clienti del negozio di esempio';

CREATE TABLE products (
    id INT PRIMARY KEY,
    sku VARCHAR(20) NOT NULL UNIQUE,
    name VARCHAR(120) NOT NULL,
    category_id INT NOT NULL,
    price DECIMAL(10, 2) NOT NULL CHECK (price >= 0),
    stock INT NOT NULL DEFAULT 0,
    weight_kg DECIMAL(8, 3),
    discontinued BOOLEAN NOT NULL DEFAULT FALSE,
    description TEXT,
    attributes JSON,
    thumbnail VARBINARY(64),
    CONSTRAINT fk_products_category FOREIGN KEY (category_id) REFERENCES categories (id)
) DEFAULT CHARSET = utf8mb4;

CREATE TABLE orders (
    id INT AUTO_INCREMENT PRIMARY KEY,
    customer_id INT NOT NULL,
    order_date DATE NOT NULL,
    status VARCHAR(20) NOT NULL,
    shipped_at DATETIME,
    CONSTRAINT fk_orders_customer FOREIGN KEY (customer_id) REFERENCES customers (id)
) DEFAULT CHARSET = utf8mb4;

CREATE TABLE order_items (
    order_id INT NOT NULL,
    line_no INT NOT NULL,
    product_id INT NOT NULL,
    quantity INT NOT NULL CHECK (quantity > 0),
    unit_price DECIMAL(10, 2) NOT NULL,
    line_total DECIMAL(12, 2) GENERATED ALWAYS AS (quantity * unit_price) STORED,
    PRIMARY KEY (order_id, line_no),
    CONSTRAINT fk_items_order FOREIGN KEY (order_id) REFERENCES orders (id),
    CONSTRAINT fk_items_product FOREIGN KEY (product_id) REFERENCES products (id)
) DEFAULT CHARSET = utf8mb4;

CREATE TABLE events (
    id BIGINT AUTO_INCREMENT PRIMARY KEY,
    occurred_at DATETIME NOT NULL,
    kind VARCHAR(20) NOT NULL,
    payload VARCHAR(200)
) DEFAULT CHARSET = utf8mb4;

CREATE INDEX ix_orders_customer ON orders (customer_id);
CREATE INDEX ix_products_category ON products (category_id);
CREATE INDEX ix_events_occurred ON events (occurred_at);"""

MYSQL_ROUTINES = """CREATE VIEW v_order_totals AS
SELECT o.id AS order_id, CONCAT(c.first_name, ' ', c.last_name) AS customer, o.order_date, o.status,
       COUNT(*) AS item_count, SUM(i.line_total) AS total
FROM orders o
JOIN customers c ON c.id = o.customer_id
JOIN order_items i ON i.order_id = o.id
GROUP BY o.id, c.first_name, c.last_name, o.order_date, o.status;

CREATE FUNCTION customer_order_count(p_customer_id INT) RETURNS INT
READS SQL DATA
RETURN (SELECT COUNT(*) FROM orders WHERE customer_id = p_customer_id);

DELIMITER $$
CREATE PROCEDURE top_customers(IN p_limit INT)
READS SQL DATA
BEGIN
    SELECT c.id AS customer_id, CONCAT(c.first_name, ' ', c.last_name) AS customer, COUNT(o.id) AS order_count
    FROM customers c
    JOIN orders o ON o.customer_id = c.id
    GROUP BY c.id, c.first_name, c.last_name
    ORDER BY order_count DESC, c.id
    LIMIT p_limit;
END$$
DELIMITER ;"""


def mysql(data):
    d = MySql()
    return "\n\n".join([
        MYSQL_DDL.format(extra_drop=""),
        *data_statements(d, data),
        "SET SESSION cte_max_recursion_depth = 200000;",
        f"""INSERT INTO events (occurred_at, kind, payload)
WITH RECURSIVE g (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM g WHERE n < {EVENT_COUNT})
SELECT TIMESTAMP '2025-01-01 00:00:00' + INTERVAL n * 5 MINUTE,
       ELT(1 + n % 5, 'login', 'logout', 'view', 'purchase', 'error'),
       CONCAT('event #', n)
FROM g;""",
        MYSQL_ROUTINES,
    ]) + "\n"


def mariadb(data):
    d = MySql()
    return "\n\n".join([
        MYSQL_DDL.format(extra_drop=", product_prices"),
        *data_statements(d, data),
        f"""INSERT INTO events (occurred_at, kind, payload)
SELECT TIMESTAMP '2025-01-01 00:00:00' + INTERVAL seq * 5 MINUTE,
       ELT(1 + seq % 5, 'login', 'logout', 'view', 'purchase', 'error'),
       CONCAT('event #', seq)
FROM seq_1_to_{EVENT_COUNT};""",
        # A system-versioned table, which only MariaDB has, with some history already in it.
        """CREATE TABLE product_prices (
    product_id INT PRIMARY KEY,
    price DECIMAL(10, 2) NOT NULL
) DEFAULT CHARSET = utf8mb4 WITH SYSTEM VERSIONING;

INSERT INTO product_prices (product_id, price) SELECT id, price FROM products;
UPDATE product_prices SET price = ROUND(price * 1.10, 2) WHERE product_id <= 10;""",
        MYSQL_ROUTINES,
    ]) + "\n"


def sqlserver(data):
    d = SqlServer()

    def identity_insert(table, statements):
        return [f"SET IDENTITY_INSERT dbo.{table} ON;\nGO", *statements, f"SET IDENTITY_INSERT dbo.{table} OFF;\nGO"]

    return "\n\n".join([
        """IF DB_ID(N'shop') IS NULL CREATE DATABASE shop;
GO
USE shop;
GO
SET NOCOUNT ON;
DROP VIEW IF EXISTS dbo.v_order_totals;
DROP PROCEDURE IF EXISTS dbo.top_customers;
DROP FUNCTION IF EXISTS dbo.customer_order_count;
DROP TABLE IF EXISTS dbo.order_items, dbo.orders, dbo.products, dbo.categories, dbo.customers, dbo.events, inventory.warehouses;
GO
IF SCHEMA_ID(N'inventory') IS NULL EXEC (N'CREATE SCHEMA inventory');
GO

CREATE TABLE dbo.categories (
    id int NOT NULL PRIMARY KEY,
    name nvarchar(60) NOT NULL,
    parent_id int NULL,
    CONSTRAINT fk_categories_parent FOREIGN KEY (parent_id) REFERENCES dbo.categories (id)
);

CREATE TABLE dbo.customers (
    id int IDENTITY(1, 1) NOT NULL PRIMARY KEY,
    first_name nvarchar(50) NOT NULL,
    last_name nvarchar(80) NOT NULL,
    email nvarchar(120) NOT NULL UNIQUE,
    city nvarchar(80) NULL,
    country nchar(2) NULL,
    birth_date date NULL,
    is_active bit NOT NULL DEFAULT 1,
    credit_limit decimal(12, 2) NULL,
    notes nvarchar(max) NULL,
    created_at datetime2(0) NOT NULL DEFAULT SYSDATETIME()
);

CREATE TABLE dbo.products (
    id int NOT NULL PRIMARY KEY,
    sku nvarchar(20) NOT NULL UNIQUE,
    name nvarchar(120) NOT NULL,
    category_id int NOT NULL,
    price decimal(10, 2) NOT NULL CHECK (price >= 0),
    stock int NOT NULL DEFAULT 0,
    weight_kg decimal(8, 3) NULL,
    discontinued bit NOT NULL DEFAULT 0,
    description nvarchar(max) NULL,
    attributes nvarchar(max) NULL CHECK (ISJSON(attributes) = 1),
    thumbnail varbinary(64) NULL,
    CONSTRAINT fk_products_category FOREIGN KEY (category_id) REFERENCES dbo.categories (id)
);

CREATE TABLE dbo.orders (
    id int IDENTITY(1, 1) NOT NULL PRIMARY KEY,
    customer_id int NOT NULL,
    order_date date NOT NULL,
    status nvarchar(20) NOT NULL,
    shipped_at datetime2(0) NULL,
    CONSTRAINT fk_orders_customer FOREIGN KEY (customer_id) REFERENCES dbo.customers (id)
);

CREATE TABLE dbo.order_items (
    order_id int NOT NULL,
    line_no int NOT NULL,
    product_id int NOT NULL,
    quantity int NOT NULL CHECK (quantity > 0),
    unit_price decimal(10, 2) NOT NULL,
    line_total AS (quantity * unit_price) PERSISTED,
    PRIMARY KEY (order_id, line_no),
    CONSTRAINT fk_items_order FOREIGN KEY (order_id) REFERENCES dbo.orders (id),
    CONSTRAINT fk_items_product FOREIGN KEY (product_id) REFERENCES dbo.products (id)
);

CREATE TABLE dbo.events (
    id bigint IDENTITY(1, 1) NOT NULL PRIMARY KEY,
    occurred_at datetime2(0) NOT NULL,
    kind nvarchar(20) NOT NULL,
    payload nvarchar(200) NULL
);

CREATE INDEX ix_orders_customer ON dbo.orders (customer_id);
CREATE INDEX ix_products_category ON dbo.products (category_id);
CREATE INDEX ix_events_occurred ON dbo.events (occurred_at);

CREATE TABLE inventory.warehouses (
    id int NOT NULL PRIMARY KEY,
    name nvarchar(80) NOT NULL,
    city nvarchar(80) NOT NULL
);

EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'Clienti del negozio di esempio',
    @level0type = N'SCHEMA', @level0name = N'dbo', @level1type = N'TABLE', @level1name = N'customers';
GO""",
        *data_statements(d, data, identity_insert),
        *d.inserts("inventory.warehouses", ["id", "name", "city"], WAREHOUSES),
        f"""WITH g AS (
    SELECT TOP ({EVENT_COUNT}) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS n
    FROM sys.all_objects a CROSS JOIN sys.all_objects b
)
INSERT INTO dbo.events (occurred_at, kind, payload)
SELECT DATEADD(minute, CAST(n * 5 AS int), '2025-01-01'),
       CHOOSE(CAST(1 + n % 5 AS int), N'login', N'logout', N'view', N'purchase', N'error'),
       CONCAT(N'event #', n)
FROM g;
GO""",
        """CREATE VIEW dbo.v_order_totals AS
SELECT o.id AS order_id, CONCAT(c.first_name, N' ', c.last_name) AS customer, o.order_date, o.status,
       COUNT(*) AS item_count, SUM(i.line_total) AS total
FROM dbo.orders o
JOIN dbo.customers c ON c.id = o.customer_id
JOIN dbo.order_items i ON i.order_id = o.id
GROUP BY o.id, c.first_name, c.last_name, o.order_date, o.status;
GO

CREATE FUNCTION dbo.customer_order_count (@customer_id int) RETURNS int
AS
BEGIN
    RETURN (SELECT COUNT(*) FROM dbo.orders WHERE customer_id = @customer_id);
END;
GO

CREATE PROCEDURE dbo.top_customers @limit int
AS
BEGIN
    SET NOCOUNT ON;
    SELECT TOP (@limit) c.id AS customer_id, CONCAT(c.first_name, N' ', c.last_name) AS customer,
           COUNT(o.id) AS order_count
    FROM dbo.customers c
    JOIN dbo.orders o ON o.customer_id = c.id
    GROUP BY c.id, c.first_name, c.last_name
    ORDER BY order_count DESC, c.id;
END;
GO""",
    ]) + "\n"


def oracle(data):
    d = Oracle()
    return "\n\n".join([
        """SET DEFINE OFF
SET SQLBLANKLINES ON
SET FEEDBACK OFF
WHENEVER SQLERROR EXIT FAILURE ROLLBACK

DROP VIEW IF EXISTS v_order_totals;
DROP PROCEDURE IF EXISTS top_customers;
DROP FUNCTION IF EXISTS customer_order_count;
DROP TABLE IF EXISTS order_items PURGE;
DROP TABLE IF EXISTS orders PURGE;
DROP TABLE IF EXISTS products PURGE;
DROP TABLE IF EXISTS categories PURGE;
DROP TABLE IF EXISTS customers PURGE;
DROP TABLE IF EXISTS events PURGE;

CREATE TABLE categories (
    id NUMBER(10) PRIMARY KEY,
    name VARCHAR2(60 CHAR) NOT NULL,
    parent_id NUMBER(10),
    CONSTRAINT fk_categories_parent FOREIGN KEY (parent_id) REFERENCES categories (id)
);

CREATE TABLE customers (
    id NUMBER(10) GENERATED BY DEFAULT ON NULL AS IDENTITY PRIMARY KEY,
    first_name VARCHAR2(50 CHAR) NOT NULL,
    last_name VARCHAR2(80 CHAR) NOT NULL,
    email VARCHAR2(120 CHAR) NOT NULL UNIQUE,
    city VARCHAR2(80 CHAR),
    country CHAR(2 CHAR),
    birth_date DATE,
    is_active NUMBER(1) DEFAULT 1 NOT NULL CHECK (is_active IN (0, 1)),
    credit_limit NUMBER(12, 2),
    notes CLOB,
    created_at TIMESTAMP DEFAULT SYSTIMESTAMP NOT NULL
);
COMMENT ON TABLE customers IS 'Clienti del negozio di esempio';
COMMENT ON COLUMN customers.credit_limit IS 'Fido in euro; NULL se non concesso';

CREATE TABLE products (
    id NUMBER(10) PRIMARY KEY,
    sku VARCHAR2(20 CHAR) NOT NULL UNIQUE,
    name VARCHAR2(120 CHAR) NOT NULL,
    category_id NUMBER(10) NOT NULL,
    price NUMBER(10, 2) NOT NULL CHECK (price >= 0),
    stock NUMBER(10) DEFAULT 0 NOT NULL,
    weight_kg NUMBER(8, 3),
    discontinued NUMBER(1) DEFAULT 0 NOT NULL CHECK (discontinued IN (0, 1)),
    description CLOB,
    attributes JSON,
    thumbnail BLOB,
    CONSTRAINT fk_products_category FOREIGN KEY (category_id) REFERENCES categories (id)
);

CREATE TABLE orders (
    id NUMBER(10) GENERATED BY DEFAULT ON NULL AS IDENTITY PRIMARY KEY,
    customer_id NUMBER(10) NOT NULL,
    order_date DATE NOT NULL,
    status VARCHAR2(20 CHAR) NOT NULL,
    shipped_at TIMESTAMP,
    CONSTRAINT fk_orders_customer FOREIGN KEY (customer_id) REFERENCES customers (id)
);

CREATE TABLE order_items (
    order_id NUMBER(10) NOT NULL,
    line_no NUMBER(10) NOT NULL,
    product_id NUMBER(10) NOT NULL,
    quantity NUMBER(10) NOT NULL CHECK (quantity > 0),
    unit_price NUMBER(10, 2) NOT NULL,
    line_total NUMBER(12, 2) GENERATED ALWAYS AS (quantity * unit_price) VIRTUAL,
    CONSTRAINT pk_order_items PRIMARY KEY (order_id, line_no),
    CONSTRAINT fk_items_order FOREIGN KEY (order_id) REFERENCES orders (id),
    CONSTRAINT fk_items_product FOREIGN KEY (product_id) REFERENCES products (id)
);

CREATE TABLE events (
    id NUMBER(19) GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    occurred_at TIMESTAMP NOT NULL,
    kind VARCHAR2(20 CHAR) NOT NULL,
    payload VARCHAR2(200 CHAR)
);

CREATE INDEX ix_orders_customer ON orders (customer_id);
CREATE INDEX ix_products_category ON products (category_id);
CREATE INDEX ix_events_occurred ON events (occurred_at);""",
        *data_statements(d, data),
        f"""INSERT INTO events (occurred_at, kind, payload)
SELECT TIMESTAMP '2025-01-01 00:00:00' + NUMTODSINTERVAL(LEVEL * 5, 'MINUTE'),
       CASE MOD(LEVEL, 5) WHEN 0 THEN 'logout' WHEN 1 THEN 'view' WHEN 2 THEN 'purchase'
                          WHEN 3 THEN 'error' ELSE 'login' END,
       'event #' || LEVEL
FROM dual CONNECT BY LEVEL <= {EVENT_COUNT};""",
        # Rows inserted with explicit ids leave the identity at 1; it continues after them instead.
        "ALTER TABLE customers MODIFY id GENERATED BY DEFAULT ON NULL AS IDENTITY (START WITH LIMIT VALUE);",
        "ALTER TABLE orders MODIFY id GENERATED BY DEFAULT ON NULL AS IDENTITY (START WITH LIMIT VALUE);",
        "COMMIT;",
        """CREATE VIEW v_order_totals AS
SELECT o.id AS order_id, c.first_name || ' ' || c.last_name AS customer, o.order_date, o.status,
       COUNT(*) AS item_count, SUM(i.line_total) AS total
FROM orders o
JOIN customers c ON c.id = o.customer_id
JOIN order_items i ON i.order_id = o.id
GROUP BY o.id, c.first_name, c.last_name, o.order_date, o.status;

CREATE OR REPLACE FUNCTION customer_order_count (p_customer_id IN NUMBER) RETURN NUMBER
IS
    v_count NUMBER;
BEGIN
    SELECT COUNT(*) INTO v_count FROM orders WHERE customer_id = p_customer_id;
    RETURN v_count;
END;
/

CREATE OR REPLACE PROCEDURE top_customers (p_limit IN NUMBER, p_result OUT SYS_REFCURSOR)
IS
BEGIN
    OPEN p_result FOR
        SELECT c.id AS customer_id, c.first_name || ' ' || c.last_name AS customer, COUNT(o.id) AS order_count
        FROM customers c
        JOIN orders o ON o.customer_id = c.id
        GROUP BY c.id, c.first_name, c.last_name
        ORDER BY order_count DESC, c.id
        FETCH FIRST p_limit ROWS ONLY;
END;
/

EXEC DBMS_STATS.GATHER_SCHEMA_STATS(USER);
EXIT""",
    ]) + "\n"


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: generate.py <output directory>")

    output = Path(sys.argv[1])
    output.mkdir(parents=True, exist_ok=True)
    data = build_data()

    for name, render in [("postgres", postgresql), ("mysql", mysql), ("mariadb", mariadb),
                         ("sqlserver", sqlserver), ("oracle", oracle)]:
        (output / f"{name}.sql").write_text(render(data), encoding="utf-8")


if __name__ == "__main__":
    main()
