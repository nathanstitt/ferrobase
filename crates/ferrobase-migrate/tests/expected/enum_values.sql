-- ferrobase migration, format 1
-- up
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "state" TEXT NOT NULL DEFAULT 'draft' CONSTRAINT "ck_notes_notes_state" CHECK ("state" IN ('draft', 'done', 'archived')),
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "state", "_version", "_seq")
SELECT "id", "state", "_version", "_seq" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");
-- down
-- This step loses the data of: notes_notes.state
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "state" TEXT NOT NULL DEFAULT 'draft' CONSTRAINT "ck_notes_notes_state" CHECK ("state" IN ('draft', 'done')),
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "state", "_version", "_seq")
SELECT "id", CASE WHEN "state" IN ('draft', 'done') THEN "state" ELSE 'draft' END, "_version", "_seq" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");
