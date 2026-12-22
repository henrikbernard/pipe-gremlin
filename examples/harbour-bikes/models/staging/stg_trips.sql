select
    trip_id,
    bike_id,
    start_station_id,
    end_station_id,
    started_at,
    ended_at,
    {{ minutes_between('started_at', 'ended_at') }} as minutes,
    rider = 'member' as is_member
from {{ source('operations', 'trips') }}
