CREATE SCHEMA bronze;
CREATE SCHEMA silver;
CREATE SCHEMA marts;

-- Bronze: exactly what the tills have.
CREATE TABLE bronze.customers (customerid int, fullname text, email text, joinedat text);
CREATE TABLE bronze.products (productid int, title text, category text, pricecents int);
CREATE TABLE bronze.sales (saleid int, productid int, customerid int, quantity int, soldat text, voided int);

-- Silver: the same, but clean.
CREATE TABLE silver.customers (id int PRIMARY KEY, name text NOT NULL, joined_on date NOT NULL);
CREATE TABLE silver.products (id int PRIMARY KEY, name text NOT NULL, category text NOT NULL, price numeric(8, 2) NOT NULL);
CREATE TABLE silver.sales (
    id int PRIMARY KEY,
    product_id int NOT NULL,
    customer_id int,
    quantity int NOT NULL,
    amount numeric(10, 2) NOT NULL,
    sold_at timestamp NOT NULL
);
COMMENT ON TABLE silver.sales IS 'Every sale that wasn''t cancelled.';
COMMENT ON COLUMN silver.sales.customer_id IS 'Empty when someone paid without a card.';
