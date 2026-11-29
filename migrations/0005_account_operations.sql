CREATE TABLE cp_account_operations (
    id bigserial PRIMARY KEY,
    actor text NOT NULL REFERENCES cp_users(mxid),
    target text NOT NULL,
    action text NOT NULL,
    outcome text NOT NULL CHECK (outcome IN ('started','completed','unconfirmed')),
    created_at timestamptz NOT NULL DEFAULT now()
);
