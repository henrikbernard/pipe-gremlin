{{ config(materialized='incremental', unique_key='trip_id') }}

select
    trips.trip_id,
    trips.started_at,
    trips.minutes,
    trips.minutes >= {{ var('long_trip_minutes') }} as is_long,
    trips.is_member,
    bikes.bike_id,
    bikes.is_electric
from {{ ref('stg_trips') }} as trips
inner join {{ ref('stg_bikes') }} as bikes using (bike_id)

{% if is_incremental() %}
where trips.started_at > (select max(started_at) from {{ this }})
{% endif %}
