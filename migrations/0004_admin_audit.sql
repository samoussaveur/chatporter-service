CREATE TABLE cp_admin_audit (
    id bigserial PRIMARY KEY,
    actor text NOT NULL REFERENCES cp_users(mxid),
    target text NOT NULL REFERENCES cp_users(mxid),
    previous_role text NOT NULL,
    new_role text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
