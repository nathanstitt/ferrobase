-- ferrobase migration, format 1
-- up
CREATE TABLE _fbtest_tokens (id TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL) STRICT;
-- down
DROP TABLE _fbtest_tokens;
