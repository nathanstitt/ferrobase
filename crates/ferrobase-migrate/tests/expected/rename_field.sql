-- ferrobase migration, format 1
-- up
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "name" TEXT,
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "name", "_version")
SELECT "id", "title", "_version" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
CREATE INDEX "ix_notes_notes:name" ON "notes_notes" ("name");
-- down
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "title" TEXT,
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "title", "_version")
SELECT "id", "name", "_version" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
CREATE INDEX "ix_notes_notes:title" ON "notes_notes" ("title");
