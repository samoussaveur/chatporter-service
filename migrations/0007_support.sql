CREATE SEQUENCE cp_support_reference_seq;

CREATE TABLE cp_support_incidents (
    id uuid PRIMARY KEY,
    title text NOT NULL,
    description text NOT NULL,
    owner text NOT NULL REFERENCES cp_users(mxid),
    impact text NOT NULL DEFAULT 'blocked' CHECK (impact IN ('continue', 'blocked', 'multiple')),
    status text NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'archived')),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE cp_support_tickets (
    id uuid PRIMARY KEY,
    reference text NOT NULL UNIQUE,
    owner text REFERENCES cp_users(mxid),
    guest_hash bytea UNIQUE,
    email text,
    kind text NOT NULL CHECK (kind IN ('help', 'issue')),
    area text NOT NULL CHECK (area IN ('login', 'messaging', 'transport', 'admin', 'other')),
    title text NOT NULL,
    description text NOT NULL,
    impact text CHECK (impact IN ('continue', 'blocked', 'multiple')),
    steps text,
    status text NOT NULL DEFAULT 'waiting' CHECK (status IN ('waiting', 'in_progress', 'instruction', 'archived')),
    priority text NOT NULL DEFAULT 'normal' CHECK (priority IN ('normal', 'high', 'critical')),
    assignee text REFERENCES cp_users(mxid),
    wait_reason text CHECK (wait_reason IN ('requester', 'internal')),
    attention boolean NOT NULL DEFAULT false,
    requested_reopen boolean NOT NULL DEFAULT false,
    version bigint NOT NULL DEFAULT 1,
    incident_id uuid REFERENCES cp_support_incidents(id),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    archived_at timestamptz,
    CHECK ((owner IS NULL) <> (guest_hash IS NULL)),
    CHECK ((status = 'instruction') = (wait_reason IS NOT NULL)),
    CHECK ((status IN ('instruction', 'in_progress')) = (assignee IS NOT NULL)),
    CHECK ((status = 'archived') = (archived_at IS NOT NULL)),
    CHECK (NOT requested_reopen OR status = 'archived')
);
CREATE INDEX cp_support_tickets_state ON cp_support_tickets(status, updated_at DESC);
CREATE INDEX cp_support_tickets_owner ON cp_support_tickets(owner, updated_at DESC);
CREATE INDEX cp_support_tickets_incident ON cp_support_tickets(incident_id);

CREATE TABLE cp_support_messages (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    ticket_id uuid NOT NULL REFERENCES cp_support_tickets(id),
    actor_id text REFERENCES cp_users(mxid),
    author text NOT NULL,
    admin_reply boolean NOT NULL,
    text text NOT NULL,
    internal boolean NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX cp_support_messages_ticket ON cp_support_messages(ticket_id, id);

CREATE TABLE cp_support_ticket_history (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    ticket_id uuid NOT NULL REFERENCES cp_support_tickets(id),
    actor_id text REFERENCES cp_users(mxid),
    author text NOT NULL,
    action text NOT NULL,
    text text,
    internal boolean NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX cp_support_ticket_history_ticket ON cp_support_ticket_history(ticket_id, id);

CREATE TABLE cp_support_incident_history (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    incident_id uuid NOT NULL REFERENCES cp_support_incidents(id),
    actor_id text NOT NULL REFERENCES cp_users(mxid),
    author text NOT NULL,
    action text NOT NULL,
    text text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX cp_support_incident_history_incident ON cp_support_incident_history(incident_id, id);

CREATE TABLE cp_support_operations (
    actor_hash bytea NOT NULL,
    operation_id uuid NOT NULL,
    fingerprint bytea NOT NULL,
    target uuid NOT NULL,
    PRIMARY KEY (actor_hash, operation_id)
);
