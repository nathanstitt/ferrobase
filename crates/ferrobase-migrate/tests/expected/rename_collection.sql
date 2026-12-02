-- ferrobase migration, format 1
-- up
CREATE TABLE "_new_notes_memos" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_notes_memos" ("id", "title", "_version", "_seq")
SELECT "id", "title", "_version", "_seq" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_memos" RENAME TO "notes_memos";
CREATE UNIQUE INDEX "ix_notes_memos:title" ON "notes_memos" ("title");
CREATE INDEX "ix_notes_memos:_seq" ON "notes_memos" ("_seq");
CREATE TABLE "_new_notes_tags" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "note" TEXT NOT NULL REFERENCES "notes_memos"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_notes_tags" ("id", "note", "_version", "_seq")
SELECT "id", "note", "_version", "_seq" FROM "notes_tags";
DROP TABLE "notes_tags";
ALTER TABLE "_new_notes_tags" RENAME TO "notes_tags";
CREATE INDEX "ix_notes_tags:_seq" ON "notes_tags" ("_seq");
-- down
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "title", "_version", "_seq")
SELECT "id", "title", "_version", "_seq" FROM "notes_memos";
DROP TABLE "notes_memos";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");
CREATE UNIQUE INDEX "ix_notes_notes:title" ON "notes_notes" ("title");
CREATE TABLE "_new_notes_tags" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "note" TEXT NOT NULL REFERENCES "notes_notes"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_notes_tags" ("id", "note", "_version", "_seq")
SELECT "id", "note", "_version", "_seq" FROM "notes_tags";
DROP TABLE "notes_tags";
ALTER TABLE "_new_notes_tags" RENAME TO "notes_tags";
CREATE INDEX "ix_notes_tags:_seq" ON "notes_tags" ("_seq");
