-- 未标记的旧连接按生产环境处理，避免漏掉生产提示。
ALTER TABLE connections ADD COLUMN environment TEXT NOT NULL DEFAULT 'production'
    CHECK(environment IN ('production','test'));
PRAGMA user_version = 5;
