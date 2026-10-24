-- Additive schema only. Request data is erased solely by the explicit Admin action.
CREATE TABLE cp_deletion_audit (
    request_id uuid PRIMARY KEY,
    reference text NOT NULL,
    deleted_by text NOT NULL REFERENCES cp_users(mxid),
    deleted_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE cp_deleted_operations (
    actor text NOT NULL REFERENCES cp_users(mxid),
    operation_id uuid NOT NULL,
    request_id uuid NOT NULL REFERENCES cp_deletion_audit(request_id),
    PRIMARY KEY(actor,operation_id)
);
CREATE TABLE cp_delete_challenges (
    challenge uuid PRIMARY KEY,
    actor text NOT NULL REFERENCES cp_users(mxid),
    request_id uuid NOT NULL REFERENCES cp_requests(id) ON DELETE CASCADE,
    request_version bigint NOT NULL,
    expires_at timestamptz NOT NULL DEFAULT now() + interval '5 minutes'
);
