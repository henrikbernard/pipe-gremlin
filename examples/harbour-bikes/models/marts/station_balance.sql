select
    stations.station_id,
    stations.station_name,
    stations.docks,
    count(*) filter (where visits.bikes_change = -1) as departures,
    count(*) filter (where visits.bikes_change = 1) as arrivals,
    sum(visits.bikes_change) as net_bikes
from {{ ref('station_visits') }} as visits
inner join {{ ref('stations') }} as stations using (station_id)
group by all
order by abs(net_bikes) desc
