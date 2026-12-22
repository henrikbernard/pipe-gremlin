{# One row for every arrival and every departure. #}

select trip_id, start_station_id as station_id, started_at as happened_at, -1 as bikes_change
from {{ ref('stg_trips') }}

union all

select trip_id, end_station_id, ended_at, 1
from {{ ref('stg_trips') }}
