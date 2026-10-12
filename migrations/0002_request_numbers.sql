-- Add public numbering without changing UUIDs, patient data or event history.
LOCK TABLE cp_requests IN ACCESS EXCLUSIVE MODE;
CREATE SEQUENCE cp_request_number_seq AS bigint MINVALUE 1;
ALTER TABLE cp_requests ADD COLUMN request_number bigint;
WITH ordered AS (
    SELECT id, row_number() OVER (ORDER BY created_at, id) AS number
    FROM cp_requests
)
UPDATE cp_requests r SET request_number = ordered.number
FROM ordered WHERE r.id = ordered.id;
SELECT setval('cp_request_number_seq', COALESCE(MAX(request_number), 0) + 1, false)
FROM cp_requests;
ALTER TABLE cp_requests ALTER COLUMN request_number SET DEFAULT nextval('cp_request_number_seq');
ALTER TABLE cp_requests ALTER COLUMN request_number SET NOT NULL;
ALTER TABLE cp_requests ADD CONSTRAINT cp_requests_number_unique UNIQUE (request_number);
ALTER TABLE cp_requests ADD CONSTRAINT cp_requests_number_positive CHECK (request_number > 0);
ALTER SEQUENCE cp_request_number_seq OWNED BY cp_requests.request_number;
