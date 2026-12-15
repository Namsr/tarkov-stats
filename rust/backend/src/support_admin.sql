CREATE TABLE IF NOT EXISTS support_notifications (
  id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL, body TEXT NOT NULL, href TEXT,
  level TEXT NOT NULL DEFAULT 'info' CHECK (level IN ('info','warn','danger')),
  language TEXT NOT NULL DEFAULT 'ru' CHECK (language IN ('ru','en','both')),
  is_active INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_support_notifications_active ON support_notifications(is_active, id);
CREATE TABLE IF NOT EXISTS support_fundraising_goals (
  id INTEGER PRIMARY KEY AUTOINCREMENT, collected_rub INTEGER NOT NULL DEFAULT 0,
  goal_rub INTEGER NOT NULL, usd_rate REAL NOT NULL DEFAULT 1,
  is_active INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL
);
