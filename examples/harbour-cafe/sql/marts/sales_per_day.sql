CREATE OR REPLACE VIEW marts.sales_per_day AS
SELECT s.sold_at::date AS day, p.category, count(*) AS sales, sum(s.quantity) AS items, sum(s.amount) AS revenue
FROM silver.sales s
JOIN silver.products p ON p.id = s.product_id
GROUP BY 1, 2;

COMMENT ON VIEW marts.sales_per_day IS 'What the café sold on every day, by kind.';
