CREATE TABLE cp_support_email_verification (
    ticket_id uuid PRIMARY KEY REFERENCES cp_support_tickets(id) ON DELETE CASCADE,
    address text NOT NULL,
    code_hash bytea NOT NULL,
    requested_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    verified_at timestamptz,
    attempts integer NOT NULL DEFAULT 0
);

CREATE TABLE cp_support_mail_queue (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    ticket_id uuid NOT NULL REFERENCES cp_support_tickets(id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('verify', 'update')),
    recipient text NOT NULL,
    verification_code text,
    created_at timestamptz NOT NULL DEFAULT now(),
    next_at timestamptz NOT NULL DEFAULT now(),
    delivered_at timestamptz,
    failed_at timestamptz,
    attempts integer NOT NULL DEFAULT 0
);
CREATE INDEX cp_support_mail_due
    ON cp_support_mail_queue (next_at) WHERE delivered_at IS NULL AND failed_at IS NULL;
CREATE INDEX cp_support_mail_recent
    ON cp_support_mail_queue (lower(recipient), created_at) WHERE kind = 'verify';
CREATE UNIQUE INDEX cp_support_mail_pending_update
    ON cp_support_mail_queue (ticket_id) WHERE kind = 'update' AND delivered_at IS NULL AND failed_at IS NULL;

CREATE FUNCTION cp_support_queue_update(target_id uuid) RETURNS void
LANGUAGE sql AS $$
    INSERT INTO cp_support_mail_queue (ticket_id, kind, recipient, next_at)
    SELECT t.id, 'update', v.address, now() + interval '10 seconds'
    FROM cp_support_tickets t
    JOIN cp_support_email_verification v ON v.ticket_id = t.id
    WHERE t.id = target_id AND t.email = v.address AND v.verified_at IS NOT NULL
    ON CONFLICT (ticket_id) WHERE kind = 'update' AND delivered_at IS NULL AND failed_at IS NULL DO NOTHING
$$;

CREATE FUNCTION cp_support_mail_after_message() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NOT NEW.internal AND NEW.admin_reply AND EXISTS (
        SELECT 1 FROM cp_support_tickets t
        WHERE t.id = NEW.ticket_id AND t.owner IS DISTINCT FROM NEW.actor_id
    ) THEN
        PERFORM cp_support_queue_update(NEW.ticket_id);
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER cp_support_mail_after_message
    AFTER INSERT ON cp_support_messages
    FOR EACH ROW EXECUTE FUNCTION cp_support_mail_after_message();

CREATE FUNCTION cp_support_mail_after_closure() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.status IS DISTINCT FROM OLD.status AND
       (NEW.status = 'archived' OR OLD.status = 'archived') THEN
        PERFORM cp_support_queue_update(NEW.id);
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER cp_support_mail_after_closure
    AFTER UPDATE OF status ON cp_support_tickets
    FOR EACH ROW EXECUTE FUNCTION cp_support_mail_after_closure();
