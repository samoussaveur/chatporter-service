ALTER TABLE cp_support_tickets DROP CONSTRAINT cp_support_tickets_area_check;
ALTER TABLE cp_support_tickets ADD CONSTRAINT cp_support_tickets_area_check
    CHECK (area IN ('login', 'messaging', 'transport', 'admin', 'other', 'contacts', 'activity', 'settings'));
