CREATE TABLE cp_support_attachments (
    id uuid PRIMARY KEY,
    ticket_id uuid REFERENCES cp_support_tickets(id),
    staging_key_hash bytea,
    staged_owner text REFERENCES cp_users(mxid),
    source_hash bytea,
    png bytea,
    width integer NOT NULL CHECK (width BETWEEN 1 AND 4096),
    height integer NOT NULL CHECK (height BETWEEN 1 AND 4096),
    position smallint CHECK (position BETWEEN 1 AND 3),
    expires_at timestamptz,
    removed_at timestamptz,
    UNIQUE (ticket_id, position),
    CHECK (width::bigint * height <= 16777216),
    CHECK (png IS NULL OR octet_length(png) BETWEEN 1 AND 8388608),
    CHECK ((ticket_id IS NULL) = (position IS NULL)),
    CHECK ((ticket_id IS NULL) = (expires_at IS NOT NULL)),
    CHECK ((removed_at IS NULL) = (png IS NOT NULL)),
    CHECK ((removed_at IS NULL) = (staging_key_hash IS NOT NULL)),
    CHECK ((removed_at IS NULL) = (source_hash IS NOT NULL))
);

CREATE INDEX cp_support_attachments_expiry ON cp_support_attachments(expires_at)
    WHERE ticket_id IS NULL;
CREATE INDEX cp_support_attachments_staging_key ON cp_support_attachments(staging_key_hash)
    WHERE ticket_id IS NULL;
