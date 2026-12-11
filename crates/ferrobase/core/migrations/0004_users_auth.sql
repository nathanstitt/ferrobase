-- ferrobase migration, format 1
-- up
ALTER TABLE "users" ADD COLUMN "disabled" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_users_disabled" CHECK ("disabled" IN (0, 1));
ALTER TABLE "users" ADD COLUMN "email" TEXT;
ALTER TABLE "users" ADD COLUMN "email_verified" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_users_email_verified" CHECK ("email_verified" IN (0, 1));
ALTER TABLE "users" ADD COLUMN "name" TEXT NOT NULL DEFAULT '';
ALTER TABLE "users" ADD COLUMN "superuser" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_users_superuser" CHECK ("superuser" IN (0, 1));
ALTER TABLE "users" ADD COLUMN "username" TEXT;
-- down
-- This step loses the data of: users.disabled, users.email, users.email_verified, users.name, users.superuser, users.username
CREATE TABLE "_new_users" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "role" TEXT NOT NULL DEFAULT 'member',
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_users" ("id", "_version", "role", "_seq")
SELECT "id", "_version", "role", "_seq" FROM "users";
DROP TABLE "users";
ALTER TABLE "_new_users" RENAME TO "users";
CREATE INDEX "ix_users:_seq" ON "users" ("_seq");
