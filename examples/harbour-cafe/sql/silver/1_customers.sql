-- The email address stays behind in bronze. Nobody needs it after this.
INSERT INTO silver.customers (id, name, joined_on)
SELECT customerid, trim(fullname), joinedat::date
FROM bronze.customers
ON CONFLICT (id) DO UPDATE SET name = excluded.name, joined_on = excluded.joined_on;
