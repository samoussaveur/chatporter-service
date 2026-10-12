CREATE TABLE cp_users (
    mxid text PRIMARY KEY,
    name text NOT NULL,
    role text NOT NULL CHECK (role IN ('standard','brancardier','regulateur','admin'))
);
CREATE TABLE cp_requests (
    id uuid PRIMARY KEY,
    creator text NOT NULL REFERENCES cp_users(mxid),
    data jsonb NOT NULL,
    assignment jsonb NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (assignment->>'status' <> 'archived' OR assignment->>'assignee' IS NULL)
);
CREATE TABLE cp_events (
    id bigserial PRIMARY KEY,
    request_id uuid NOT NULL REFERENCES cp_requests(id),
    actor text NOT NULL REFERENCES cp_users(mxid),
    actor_name text NOT NULL,
    kind text NOT NULL,
    content jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX cp_events_request ON cp_events(request_id,id);
CREATE TABLE cp_operations (
    actor text NOT NULL REFERENCES cp_users(mxid),
    operation_id uuid NOT NULL,
    fingerprint text NOT NULL,
    request_id uuid NOT NULL REFERENCES cp_requests(id),
    PRIMARY KEY(actor,operation_id)
);
