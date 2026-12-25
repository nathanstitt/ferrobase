-- ferrobase migration, format 1
-- up
CREATE INDEX "ix_users:role,id" ON "users" ("role", "id");
-- down
DROP INDEX "ix_users:role,id";
