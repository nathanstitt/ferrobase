-- ferrobase migration, format 1
-- up
CREATE TABLE "rmt_boards" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "owner" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "rank" INTEGER CONSTRAINT "ck_rmt_boards_rank" CHECK ("rank" BETWEEN -9007199254740991 AND 9007199254740991),
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_rmt_boards:_seq" ON "rmt_boards" ("_seq");
CREATE TABLE "rmt_drops" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "data" TEXT CONSTRAINT "ck_rmt_drops_data" CHECK (json_valid("data") AND octet_length("data") <= 16),
    "note" TEXT CONSTRAINT "ck_rmt_drops_note" CHECK (octet_length("note") <= 10),
    "owner" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_rmt_drops:_seq" ON "rmt_drops" ("_seq");
CREATE TABLE "rmt_items" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "owner" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "rank" INTEGER CONSTRAINT "ck_rmt_items_rank" CHECK ("rank" BETWEEN -9007199254740991 AND 9007199254740991),
    "secret" TEXT,
    "stamp" TEXT,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_rmt_items:_seq" ON "rmt_items" ("_seq");
-- down
-- This step loses the data of: rmt_boards, rmt_drops, rmt_items
DROP TABLE "rmt_items";
DROP TABLE "rmt_drops";
DROP TABLE "rmt_boards";
