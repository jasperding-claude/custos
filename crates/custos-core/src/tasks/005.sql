ALTER TABLE connections ADD COLUMN environment TEXT NOT NULL DEFAULT 'production'
    CHECK(environment IN ('production','test'));
PRAGMA user_version = 5;
