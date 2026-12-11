DROP TRIGGER "_notes_notes:fts_ad";
DROP TRIGGER "_notes_notes:fts_ai";
DROP TRIGGER "_notes_notes:fts_au";
DROP TABLE "_notes_notes:fts";
CREATE TABLE "_new_notes_notes" (
    "id" TEXT NOT NULL UNIQUE,
    "body" TEXT NOT NULL,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0,
    "_doc" INTEGER PRIMARY KEY
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "body", "title", "_version", "_seq", "_doc")
SELECT "id", COALESCE("body", ''), "title", "_version", "_seq", "_doc" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");
CREATE VIRTUAL TABLE "_notes_notes:fts" USING fts5(
    "title", "body",
    content='notes_notes', content_rowid='_doc',
    tokenize='unicode61 remove_diacritics 2', prefix='2 3'
);
INSERT INTO "_notes_notes:fts"("_notes_notes:fts") VALUES ('rebuild');
CREATE TRIGGER "_notes_notes:fts_ai" AFTER INSERT ON "notes_notes" BEGIN
    INSERT INTO "_notes_notes:fts"(rowid, "title", "body") VALUES (new."_doc", new."title", new."body");
END;
CREATE TRIGGER "_notes_notes:fts_ad" AFTER DELETE ON "notes_notes" BEGIN
    INSERT INTO "_notes_notes:fts"("_notes_notes:fts", rowid, "title", "body") VALUES ('delete', old."_doc", old."title", old."body");
END;
CREATE TRIGGER "_notes_notes:fts_au" AFTER UPDATE OF "title", "body", "_doc" ON "notes_notes"
WHEN old."title" IS NOT new."title" OR old."body" IS NOT new."body" OR old."_doc" IS NOT new."_doc" BEGIN
    INSERT INTO "_notes_notes:fts"("_notes_notes:fts", rowid, "title", "body") VALUES ('delete', old."_doc", old."title", old."body");
    INSERT INTO "_notes_notes:fts"(rowid, "title", "body") VALUES (new."_doc", new."title", new."body");
END;