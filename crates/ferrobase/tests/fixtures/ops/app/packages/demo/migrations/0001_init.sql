-- ferrobase migration, format 1
-- up
CREATE TABLE "demo_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "attachment" TEXT CONSTRAINT "ck_demo_notes_attachment" CHECK (length("attachment") = 26),
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_demo_notes:_seq" ON "demo_notes" ("_seq");
-- down
-- This step loses the data of: demo_notes
-- This step frees the files of: demo/notes.attachment
DROP TABLE "demo_notes";
