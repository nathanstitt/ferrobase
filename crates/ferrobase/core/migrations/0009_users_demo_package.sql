-- ferrobase migration, format 1
-- up
ALTER TABLE "users" ADD COLUMN "demo_package" TEXT;
-- down
-- This step loses the data of: users.demo_package
CREATE TABLE "_new_users" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "role" TEXT NOT NULL DEFAULT 'member',
    "_seq" INTEGER NOT NULL DEFAULT 0,
    "disabled" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_users_disabled" CHECK ("disabled" IN (0, 1)),
    "email" TEXT,
    "email_verified" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_users_email_verified" CHECK ("email_verified" IN (0, 1)),
    "name" TEXT NOT NULL DEFAULT '',
    "superuser" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_users_superuser" CHECK ("superuser" IN (0, 1)),
    "username" TEXT,
    "deleted" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_users_deleted" CHECK ("deleted" IN (0, 1))
) STRICT;
INSERT INTO "_new_users" ("id", "_version", "role", "_seq", "disabled", "email", "email_verified", "name", "superuser", "username", "deleted")
SELECT "id", "_version", "role", "_seq", "disabled", "email", "email_verified", "name", "superuser", "username", "deleted" FROM "users";
DROP TABLE "users";
ALTER TABLE "_new_users" RENAME TO "users";
CREATE INDEX "ix_users:_seq" ON "users" ("_seq");
