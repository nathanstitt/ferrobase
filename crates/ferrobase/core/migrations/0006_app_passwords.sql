-- ferrobase migration, format 1
-- up
CREATE TABLE "app_passwords" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "created" INTEGER NOT NULL CONSTRAINT "ck_app_passwords_created" CHECK ("created" BETWEEN -8640000000000000 AND 8640000000000000),
    "last_used" INTEGER CONSTRAINT "ck_app_passwords_last_used" CHECK ("last_used" BETWEEN -8640000000000000 AND 8640000000000000),
    "name" TEXT NOT NULL,
    "scopes" TEXT NOT NULL,
    "user" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_app_passwords:user" ON "app_passwords" ("user");
CREATE INDEX "ix_app_passwords:_seq" ON "app_passwords" ("_seq");
-- down
-- This step loses the data of: app_passwords
DROP TABLE "app_passwords";
