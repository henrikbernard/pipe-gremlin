{% macro minutes_between(start, finish) -%}
  round(epoch({{ finish }} - {{ start }}) / 60.0, 1)
{%- endmacro %}
