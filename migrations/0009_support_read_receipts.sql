ALTER TABLE cp_support_tickets
    ADD COLUMN requester_update_at timestamptz,
    ADD COLUMN requester_seen_at timestamptz;

CREATE FUNCTION cp_support_requester_message() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.admin_reply AND NOT NEW.internal THEN
        UPDATE cp_support_tickets SET requester_update_at=now()
        WHERE id=NEW.ticket_id AND owner IS NOT NULL AND owner IS DISTINCT FROM NEW.actor_id;
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER cp_support_requester_message
    AFTER INSERT ON cp_support_messages
    FOR EACH ROW EXECUTE FUNCTION cp_support_requester_message();

CREATE FUNCTION cp_support_requester_status() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.status IS DISTINCT FROM OLD.status AND
       (NEW.status = 'archived' OR OLD.status = 'archived') AND NEW.owner IS NOT NULL THEN
        NEW.requester_update_at := now();
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER cp_support_requester_status
    BEFORE UPDATE OF status ON cp_support_tickets
    FOR EACH ROW EXECUTE FUNCTION cp_support_requester_status();
