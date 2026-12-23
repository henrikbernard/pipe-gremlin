-- The café is never closed, so a day without sales is a day that didn't come through.
SELECT day::date
FROM generate_series((SELECT min(day) FROM marts.sales_per_day), (SELECT max(day) FROM marts.sales_per_day), interval '1 day') AS day
WHERE day::date NOT IN (SELECT day FROM marts.sales_per_day)
