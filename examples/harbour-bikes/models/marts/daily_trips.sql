with days as (

    select
        cast(started_at as date) as day,
        count(*) as trips,
        count(*) filter (where is_member) as member_trips,
        round(avg(minutes), 1) as average_minutes
    from {{ ref('stg_trips') }}
    group by 1

)

select
    days.*,
    weather.temperature_c,
    weather.rain_mm,
    weather.rain_mm > 0 as was_rainy
from days
left join {{ ref('weather') }} as weather using (day)
order by day
