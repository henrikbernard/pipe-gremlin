select
    bike_id,
    model,
    bought_on,
    last_serviced_on,
    model = 'electric' as is_electric
from {{ source('operations', 'bikes') }}
