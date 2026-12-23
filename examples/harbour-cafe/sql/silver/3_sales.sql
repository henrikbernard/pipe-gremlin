TRUNCATE silver.sales;

INSERT INTO silver.sales (id, product_id, customer_id, quantity, amount, sold_at)
SELECT s.saleid, s.productid, s.customerid, s.quantity, s.quantity * p.price, s.soldat::timestamp
FROM bronze.sales s
JOIN silver.products p ON p.id = s.productid
WHERE s.voided = 0;
