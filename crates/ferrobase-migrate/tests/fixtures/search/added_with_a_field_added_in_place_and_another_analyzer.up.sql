DROP TRIGGER "_notes_notes:fts_ad";
DROP TRIGGER "_notes_notes:fts_ai";
DROP TRIGGER "_notes_notes:fts_au";
DROP TABLE "_notes_notes:fts";
ALTER TABLE "notes_notes" ADD COLUMN "extra" TEXT;
CREATE VIRTUAL TABLE "_notes_notes:fts" USING fts5(
    "title", "body",
    content='notes_notes', content_rowid='_doc',
    tokenize='trigram remove_diacritics 1'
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