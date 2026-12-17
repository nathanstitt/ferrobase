-- ferrobase migration, format 1
-- up
CREATE TABLE "_new_demo_notes" (
    "id" TEXT NOT NULL UNIQUE,
    "attachment" TEXT CONSTRAINT "ck_demo_notes_attachment" CHECK (length("attachment") = 26),
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0,
    "_doc" INTEGER PRIMARY KEY
) STRICT;
INSERT INTO "_new_demo_notes" ("id", "attachment", "title", "_version", "_seq")
SELECT "id", "attachment", "title", "_version", "_seq" FROM "demo_notes";
DROP TABLE "demo_notes";
ALTER TABLE "_new_demo_notes" RENAME TO "demo_notes";
CREATE INDEX "ix_demo_notes:_seq" ON "demo_notes" ("_seq");
CREATE VIRTUAL TABLE "_demo_notes:fts" USING fts5(
    "title",
    content='demo_notes', content_rowid='_doc',
    tokenize='unicode61 remove_diacritics 2', prefix='2 3'
);
INSERT INTO "_demo_notes:fts"("_demo_notes:fts") VALUES ('rebuild');
CREATE TRIGGER "_demo_notes:fts_ai" AFTER INSERT ON "demo_notes" BEGIN
    INSERT INTO "_demo_notes:fts"(rowid, "title") VALUES (new."_doc", new."title");
END;
CREATE TRIGGER "_demo_notes:fts_ad" AFTER DELETE ON "demo_notes" BEGIN
    INSERT INTO "_demo_notes:fts"("_demo_notes:fts", rowid, "title") VALUES ('delete', old."_doc", old."title");
END;
CREATE TRIGGER "_demo_notes:fts_au" AFTER UPDATE OF "title", "_doc" ON "demo_notes"
WHEN old."title" IS NOT new."title" OR old."_doc" IS NOT new."_doc" BEGIN
    INSERT INTO "_demo_notes:fts"("_demo_notes:fts", rowid, "title") VALUES ('delete', old."_doc", old."title");
    INSERT INTO "_demo_notes:fts"(rowid, "title") VALUES (new."_doc", new."title");
END;
-- down
DROP TRIGGER "_demo_notes:fts_ad";
DROP TRIGGER "_demo_notes:fts_ai";
DROP TRIGGER "_demo_notes:fts_au";
DROP TABLE "_demo_notes:fts";
CREATE TABLE "_new_demo_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "attachment" TEXT CONSTRAINT "ck_demo_notes_attachment" CHECK (length("attachment") = 26),
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_demo_notes" ("id", "attachment", "title", "_version", "_seq")
SELECT "id", "attachment", "title", "_version", "_seq" FROM "demo_notes";
DROP TABLE "demo_notes";
ALTER TABLE "_new_demo_notes" RENAME TO "demo_notes";
CREATE INDEX "ix_demo_notes:_seq" ON "demo_notes" ("_seq");
