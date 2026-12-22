-- Every day with trips should have a weather reading.
select day from {{ ref('daily_trips') }} where temperature_c is null
