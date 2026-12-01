-- ferrobase migration, format 1
-- up
-- This step loses the data of: notes_notes.state
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "state" TEXT CONSTRAINT "ck_notes_notes_state" CHECK ("state" IN ('draft', 'done')),
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "state", "_version")
SELECT "id", CASE WHEN "state" IS NULL OR "state" IN ('draft', 'done') THEN "state" ELSE 'draft' END, "_version" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
-- down
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "state" TEXT CONSTRAINT "ck_notes_notes_state" CHECK ("state" IN ('draft', 'done', 'old')),
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "state", "_version")
SELECT "id", "state", "_version" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
