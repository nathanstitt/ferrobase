DROP TRIGGER "_notes_notes:fts_ad";
DROP TRIGGER "_notes_notes:fts_ai";
DROP TRIGGER "_notes_notes:fts_au";
DROP TABLE "_notes_notes:fts";
CREATE TABLE "_new_notes_memos" (
    "id" TEXT NOT NULL UNIQUE,
    "body" TEXT,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0,
    "_doc" INTEGER PRIMARY KEY
) STRICT;
INSERT INTO "_new_notes_memos" ("id", "body", "title", "_version", "_seq", "_doc")
SELECT "id", "body", "title", "_version", "_seq", "_doc" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_memos" RENAME TO "notes_memos";
CREATE INDEX "ix_notes_memos:_seq" ON "notes_memos" ("_seq");
CREATE VIRTUAL TABLE "_notes_memos:fts" USING fts5(
    "title", "body",
    content='notes_memos', content_rowid='_doc',
    tokenize='unicode61 remove_diacritics 2', prefix='2 3'
);
INSERT INTO "_notes_memos:fts"("_notes_memos:fts") VALUES ('rebuild');
CREATE TRIGGER "_notes_memos:fts_ai" AFTER INSERT ON "notes_memos" BEGIN
    INSERT INTO "_notes_memos:fts"(rowid, "title", "body") VALUES (new."_doc", new."title", new."body");
END;
CREATE TRIGGER "_notes_memos:fts_ad" AFTER DELETE ON "notes_memos" BEGIN
    INSERT INTO "_notes_memos:fts"("_notes_memos:fts", rowid, "title", "body") VALUES ('delete', old."_doc", old."title", old."body");
END;
CREATE TRIGGER "_notes_memos:fts_au" AFTER UPDATE OF "title", "body", "_doc" ON "notes_memos"
WHEN old."title" IS NOT new."title" OR old."body" IS NOT new."body" OR old."_doc" IS NOT new."_doc" BEGIN
    INSERT INTO "_notes_memos:fts"("_notes_memos:fts", rowid, "title", "body") VALUES ('delete', old."_doc", old."title", old."body");
    INSERT INTO "_notes_memos:fts"(rowid, "title", "body") VALUES (new."_doc", new."title", new."body");
END;