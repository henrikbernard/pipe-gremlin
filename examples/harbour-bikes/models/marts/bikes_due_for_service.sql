select
    bikes.bike_id,
    bikes.model,
    bikes.last_serviced_on,
    count(history.trip_id) as trips,
    round(sum(history.minutes) / 60, 1) as hours_ridden
from {{ ref('stg_bikes') }} as bikes
left join {{ ref('trip_history') }} as history using (bike_id)
group by all
having hours_ridden > 12
order by hours_ridden desc
