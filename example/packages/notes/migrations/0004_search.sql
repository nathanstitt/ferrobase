-- ferrobase migration, format 1
-- up
CREATE TABLE "_new_notes_notes" (
    "id" TEXT NOT NULL UNIQUE,
    "author" TEXT REFERENCES "notes_authors"("id") ON DELETE SET NULL,
    "owner" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "private" INTEGER NOT NULL CONSTRAINT "ck_notes_notes_private" CHECK ("private" IN (0, 1)),
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0,
    "_doc" INTEGER PRIMARY KEY
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "author", "owner", "private", "title", "_version", "_seq")
SELECT "id", "author", "owner", "private", "title", "_version", "_seq" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");
CREATE VIRTUAL TABLE "_notes_notes:fts" USING fts5(
    "title",
    content='notes_notes', content_rowid='_doc',
    tokenize='unicode61 remove_diacritics 2', prefix='2 3'
);
INSERT INTO "_notes_notes:fts"("_notes_notes:fts") VALUES ('rebuild');
CREATE TRIGGER "_notes_notes:fts_ai" AFTER INSERT ON "notes_notes" BEGIN
    INSERT INTO "_notes_notes:fts"(rowid, "title") VALUES (new."_doc", new."title");
END;
CREATE TRIGGER "_notes_notes:fts_ad" AFTER DELETE ON "notes_notes" BEGIN
    INSERT INTO "_notes_notes:fts"("_notes_notes:fts", rowid, "title") VALUES ('delete', old."_doc", old."title");
END;
CREATE TRIGGER "_notes_notes:fts_au" AFTER UPDATE OF "title", "_doc" ON "notes_notes"
WHEN old."title" IS NOT new."title" OR old."_doc" IS NOT new."_doc" BEGIN
    INSERT INTO "_notes_notes:fts"("_notes_notes:fts", rowid, "title") VALUES ('delete', old."_doc", old."title");
    INSERT INTO "_notes_notes:fts"(rowid, "title") VALUES (new."_doc", new."title");
END;
-- down
DROP TRIGGER "_notes_notes:fts_ad";
DROP TRIGGER "_notes_notes:fts_ai";
DROP TRIGGER "_notes_notes:fts_au";
DROP TABLE "_notes_notes:fts";
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "owner" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "private" INTEGER NOT NULL CONSTRAINT "ck_notes_notes_private" CHECK ("private" IN (0, 1)),
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0,
    "author" TEXT REFERENCES "notes_authors"("id") ON DELETE SET NULL
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "owner", "private", "title", "_version", "_seq", "author")
SELECT "id", "owner", "private", "title", "_version", "_seq", "author" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");
