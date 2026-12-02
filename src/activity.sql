-- Fixed disclosure cells: Paris civil hour × origin × set of destinations × type.
-- A request belongs to one cell even when several destinations match.
-- A wider rollup containing a suppressed cell is itself suppressed.
WITH cohort AS (
    SELECT r.id, r.created_at, r.assignment,
           date_trunc('hour',r.created_at AT TIME ZONE 'Europe/Paris') AS cell_hour,
           coalesce(r.data->'origin_location'->>'parent_id',r.data->'origin_location'->>'id','legacy') AS origin,
           CASE WHEN r.data ? 'additional_destinations' THEN
               ARRAY(
                   SELECT DISTINCT service FROM (
                       SELECT coalesce(r.data->'destination_location'->>'parent_id',
                                       r.data->'destination_location'->>'id','legacy') AS service
                       UNION ALL
                       SELECT coalesce(place->'location'->>'parent_id',place->'location'->>'id','legacy')
                       FROM jsonb_array_elements(r.data->'additional_destinations') AS place
                   ) services ORDER BY service
               )
           ELSE ARRAY[coalesce(r.data->'destination_location'->>'parent_id',
                               r.data->'destination_location'->>'id','legacy')]
           END AS destination,
           coalesce(r.data->>'request_type','legacy') AS kind
    FROM cp_requests r
    WHERE r.created_at >= ($1::date::timestamp AT TIME ZONE 'Europe/Paris')
      AND r.created_at < (($2::date + 1)::timestamp AT TIME ZONE 'Europe/Paris')
), scoped AS MATERIALIZED (
    SELECT * FROM cohort c
    WHERE ($4::text IS NULL OR c.origin=$4)
      AND ($5::text IS NULL OR $5=ANY(c.destination))
      AND ($6::text IS NULL OR c.kind=$6)
), timeline AS (
    SELECT e.request_id,e.id,e.actor,e.created_at,e.content,
           lead(e.created_at) OVER (PARTITION BY e.request_id ORDER BY e.id) AS next_at
    FROM cp_events e JOIN scoped c ON c.id=e.request_id
    WHERE e.kind='transition'
), facts AS (
    SELECT request_id,
           (array_agg(created_at ORDER BY id) FILTER (WHERE content->'action'->>'type'='assign'))[1] AS assigned_at,
           (array_agg(content->'after'->>'assignee' ORDER BY id) FILTER (WHERE content->'action'->>'type'='assign'))[1] AS staff,
           (array_agg(created_at ORDER BY id DESC) FILTER (WHERE content->'after'->>'status'='archived'))[1] AS closed_at,
           (array_agg(actor ORDER BY id DESC) FILTER (WHERE content->'after'->>'status'='archived'))[1] AS closer,
           sum(extract(epoch FROM (next_at-created_at))/60)
               FILTER (WHERE content->'after'->>'status'='instruction')::float8 AS minutes
    FROM timeline GROUP BY request_id
), events AS MATERIALIZED (
    SELECT c.*, f.assigned_at, f.staff, f.closed_at, f.closer,
           coalesce(f.minutes,0.0) AS instruction_minutes,
           c.assignment->>'status'='archived' AND c.assignment->>'reason'='accompli'
             AND f.closed_at IS NOT NULL AS completed
    FROM scoped c LEFT JOIN facts f ON f.request_id=c.id
), cells AS (
    SELECT cell_hour,origin,destination,kind,count(*) >= $7::bigint AS volume_ok,
           count(*) FILTER (WHERE completed AND assigned_at IS NOT NULL) >= $7::bigint
             AND count(DISTINCT staff) FILTER (WHERE completed) >= $8::bigint
             AND count(DISTINCT closer) FILTER (WHERE completed) >= $8::bigint AS perf_ok
    FROM events GROUP BY cell_hour,origin,destination,kind
), report AS (
    SELECT date_trunc($3, e.cell_hour) AS start, e.kind,
           count(*) AS received,
           count(*) FILTER (WHERE e.assignment->>'status'<>'archived') AS open,
           count(*) FILTER (WHERE e.completed) AS completed,
           count(DISTINCT e.staff) FILTER (WHERE e.completed) AS staff,
           bool_and(c.volume_ok) AS volume_ok,
           bool_and(c.perf_ok) AS perf_ok,
           avg(extract(epoch FROM (e.closed_at-e.assigned_at))/60) FILTER (WHERE e.completed)::float8 AS average_minutes,
           percentile_cont(0.5) WITHIN GROUP (ORDER BY extract(epoch FROM (e.closed_at-e.assigned_at))/60) FILTER (WHERE e.completed) AS median_minutes,
           percentile_cont(0.9) WITHIN GROUP (ORDER BY extract(epoch FROM (e.closed_at-e.assigned_at))/60) FILTER (WHERE e.completed) AS p90_minutes,
           avg(extract(epoch FROM (e.assigned_at-e.created_at))/60) FILTER (WHERE e.completed)::float8 AS assignment_minutes,
           avg(extract(epoch FROM (e.closed_at-e.created_at))/60) FILTER (WHERE e.completed)::float8 AS total_minutes,
           avg(e.instruction_minutes) FILTER (WHERE e.completed) AS instruction_minutes
    FROM events e JOIN cells c USING (cell_hour,origin,destination,kind)
    GROUP BY GROUPING SETS ((), (date_trunc($3,e.cell_hour)), (e.kind))
), flow_counts AS (
    SELECT flow.axis, flow.departure, flow.arrival,
           CASE WHEN bool_and(c.volume_ok) THEN count(*) END AS received
    FROM events e JOIN cells c USING (cell_hour,origin,destination,kind)
    CROSS JOIN LATERAL (
        SELECT 'origins'::text AS axis, e.origin AS departure, NULL::text AS arrival
        UNION ALL
        SELECT 'destinations', NULL, service FROM unnest(e.destination) service
        WHERE $5::text IS NULL OR service = $5
        UNION ALL
        SELECT 'routes', e.origin, service FROM unnest(e.destination) service
        WHERE $5::text IS NULL OR service = $5
    ) flow
    GROUP BY flow.axis, flow.departure, flow.arrival
), flow_json AS (
    SELECT jsonb_agg(to_jsonb(f) ORDER BY received DESC NULLS LAST, departure, arrival) AS rows
    FROM flow_counts f
)

SELECT to_char(start,'YYYY-MM-DD HH24:MI') AS bucket,kind,received,open,completed,staff,
       coalesce(volume_ok,false) AS volume_ok,coalesce(perf_ok,false) AS perf_ok,
       average_minutes,median_minutes,p90_minutes,assignment_minutes,total_minutes,instruction_minutes,
       CASE WHEN start IS NULL AND kind IS NULL THEN (SELECT rows FROM flow_json) END AS flows
FROM report WHERE received>0 ORDER BY start NULLS FIRST,kind NULLS FIRST
