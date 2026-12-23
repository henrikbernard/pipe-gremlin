INSERT INTO silver.products (id, name, category, price)
SELECT productid, trim(title), lower(trim(category)), pricecents / 100.0
FROM bronze.products
ON CONFLICT (id) DO UPDATE SET name = excluded.name, category = excluded.category, price = excluded.price;
