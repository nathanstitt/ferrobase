-- ferrobase migration, format 1
-- up
CREATE TABLE "_new_notes_memos" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;
INSERT INTO "_new_notes_memos" ("id", "title", "_version")
SELECT "id", "title", "_version" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_memos" RENAME TO "notes_memos";
CREATE UNIQUE INDEX "ix_notes_memos_title" ON "notes_memos" ("title");
CREATE TABLE "_new_notes_tags" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "note" TEXT NOT NULL REFERENCES "notes_memos"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;
INSERT INTO "_new_notes_tags" ("id", "note", "_version")
SELECT "id", "note", "_version" FROM "notes_tags";
DROP TABLE "notes_tags";
ALTER TABLE "_new_notes_tags" RENAME TO "notes_tags";
-- down
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "title", "_version")
SELECT "id", "title", "_version" FROM "notes_memos";
DROP TABLE "notes_memos";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
CREATE UNIQUE INDEX "ix_notes_notes_title" ON "notes_notes" ("title");
CREATE TABLE "_new_notes_tags" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "note" TEXT NOT NULL REFERENCES "notes_notes"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;
INSERT INTO "_new_notes_tags" ("id", "note", "_version")
SELECT "id", "note", "_version" FROM "notes_tags";
DROP TABLE "notes_tags";
ALTER TABLE "_new_notes_tags" RENAME TO "notes_tags";
