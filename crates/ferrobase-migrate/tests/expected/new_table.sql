-- ferrobase migration, format 1
-- up
CREATE TABLE "notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "count" INTEGER NOT NULL DEFAULT 0,
    "data" TEXT CONSTRAINT "ck_notes_notes_data" CHECK (json_valid("data")),
    "due" INTEGER,
    "owner" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "parent" TEXT REFERENCES "notes_notes"("id") ON DELETE SET NULL,
    "pinned" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_notes_notes_pinned" CHECK ("pinned" IN (0, 1)),
    "score" REAL,
    "state" TEXT NOT NULL DEFAULT 'draft' CONSTRAINT "ck_notes_notes_state" CHECK ("state" IN ('draft', 'done')),
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;
CREATE INDEX "ix_notes_notes_owner" ON "notes_notes" ("owner");
CREATE UNIQUE INDEX "ix_notes_notes_owner_title" ON "notes_notes" ("owner", "title");
-- down
-- This step loses the data of: notes_notes
DROP TABLE "notes_notes";
