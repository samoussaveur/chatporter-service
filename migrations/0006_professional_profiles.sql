ALTER TABLE cp_users
    ADD COLUMN job_title text CHECK (char_length(job_title) BETWEEN 1 AND 100),
    ADD COLUMN service_name text CHECK (char_length(service_name) BETWEEN 1 AND 100);

CREATE TABLE cp_professional_profile_audit (
    id bigserial PRIMARY KEY,
    actor text NOT NULL REFERENCES cp_users(mxid),
    target text NOT NULL REFERENCES cp_users(mxid),
    created_at timestamptz NOT NULL DEFAULT now()
);
