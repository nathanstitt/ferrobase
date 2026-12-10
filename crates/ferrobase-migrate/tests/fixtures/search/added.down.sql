DROP TRIGGER "_notes_notes:fts_ad";
DROP TRIGGER "_notes_notes:fts_ai";
DROP TRIGGER "_notes_notes:fts_au";
DROP TABLE "_notes_notes:fts";
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "body" TEXT,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "body", "title", "_version", "_seq")
SELECT "id", "body", "title", "_version", "_seq" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");