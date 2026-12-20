-- ferrobase migration, format 1
-- up
CREATE TABLE "drive_items" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "file" TEXT CONSTRAINT "ck_drive_items_file" CHECK (length("file") = 26),
    "is_folder" INTEGER NOT NULL CONSTRAINT "ck_drive_items_is_folder" CHECK ("is_folder" IN (0, 1)),
    "name" TEXT NOT NULL,
    "owner" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "parent" TEXT REFERENCES "drive_items"("id") ON DELETE CASCADE,
    "trashed_at" INTEGER CONSTRAINT "ck_drive_items_trashed_at" CHECK ("trashed_at" BETWEEN -8640000000000000 AND 8640000000000000),
    "updated" INTEGER CONSTRAINT "ck_drive_items_updated" CHECK ("updated" BETWEEN -8640000000000000 AND 8640000000000000),
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_drive_items:parent" ON "drive_items" ("parent");
CREATE INDEX "ix_drive_items:owner" ON "drive_items" ("owner");
CREATE INDEX "ix_drive_items:_seq" ON "drive_items" ("_seq");
CREATE TABLE "drive_shares" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "item" TEXT NOT NULL REFERENCES "drive_items"("id") ON DELETE CASCADE,
    "role" TEXT CONSTRAINT "ck_drive_shares_role" CHECK ("role" IN ('reader', 'writer')),
    "user" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX "ix_drive_shares:item,user" ON "drive_shares" ("item", "user");
CREATE INDEX "ix_drive_shares:user" ON "drive_shares" ("user");
CREATE INDEX "ix_drive_shares:_seq" ON "drive_shares" ("_seq");
-- down
-- This step loses the data of: drive_items, drive_shares
-- This step frees the files of: drive/items.file
DROP TABLE "drive_items";
DROP TABLE "drive_shares";
