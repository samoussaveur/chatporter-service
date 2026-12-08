ALTER TABLE cp_requests ADD COLUMN archived_at timestamptz;

UPDATE cp_requests r
SET archived_at = COALESCE(last_archive.created_at, r.updated_at)
FROM (
    SELECT DISTINCT ON (id) id, created_at
    FROM (
        SELECT request_id AS id, created_at, id AS event_id
        FROM cp_events
        WHERE kind = 'transition' AND content->'after'->>'status' = 'archived'
    ) archive_events
    ORDER BY id, event_id DESC
) last_archive
WHERE r.id = last_archive.id AND r.assignment->>'status' = 'archived';

UPDATE cp_requests SET archived_at = updated_at
WHERE assignment->>'status' = 'archived' AND archived_at IS NULL;

CREATE FUNCTION cp_set_request_archived_at() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.assignment->>'status' = 'archived' THEN
        IF TG_OP = 'INSERT' THEN
            NEW.archived_at := COALESCE(NEW.archived_at, NEW.updated_at);
        ELSIF OLD.assignment->>'status' IS DISTINCT FROM 'archived' THEN
            NEW.archived_at := NEW.updated_at;
        END IF;
    ELSE
        NEW.archived_at := NULL;
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER cp_request_archived_at
    BEFORE INSERT OR UPDATE OF assignment ON cp_requests
    FOR EACH ROW EXECUTE FUNCTION cp_set_request_archived_at();

ALTER TABLE cp_requests ADD CONSTRAINT cp_requests_archived_at_state
    CHECK ((archived_at IS NOT NULL) = (assignment->>'status' = 'archived'));

CREATE INDEX cp_requests_status_created_id
    ON cp_requests ((assignment->>'status'), created_at DESC, id);
CREATE INDEX cp_requests_archive_date_id
    ON cp_requests (archived_at DESC, id)
    WHERE assignment->>'status' = 'archived';
