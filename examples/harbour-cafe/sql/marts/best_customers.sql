CREATE OR REPLACE VIEW marts.best_customers AS
SELECT c.id, c.name, count(*) AS visits, sum(s.amount) AS spent, max(s.sold_at)::date AS last_visit
FROM silver.customers c
JOIN silver.sales s ON s.customer_id = c.id
GROUP BY c.id, c.name;

COMMENT ON VIEW marts.best_customers IS 'Everyone with a card, and what they spent.';
