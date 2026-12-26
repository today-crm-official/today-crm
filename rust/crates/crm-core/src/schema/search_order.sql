-- Порядок и видимость найденного без чтения самих карточек (sql/search/matched.rs).
-- Широкое слово находит десятки тысяч записей, а на странице их десяток.
CREATE INDEX IF NOT EXISTS idx_contacts_name_live ON contacts(name COLLATE NOCASE, id) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_companies_name_live ON companies(name COLLATE NOCASE, id) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_deals_updated_live ON deals(updated_at, id, stage_id) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_deals_owner_cards ON deals(owner_id, deleted_at, contact_id, company_id);
CREATE INDEX IF NOT EXISTS idx_contacts_trash ON contacts(deleted_at) WHERE deleted_at IS NOT NULL;
