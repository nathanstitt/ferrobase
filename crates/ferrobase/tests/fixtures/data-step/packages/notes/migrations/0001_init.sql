-- ferrobase migration, format 1
-- up
CREATE TABLE "notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");
-- The rows that the data step of the next migration reads.
INSERT INTO "notes_notes" ("id", "title") VALUES ('0000000000000000000000000A', 'Hello World');
INSERT INTO "notes_notes" ("id", "title") VALUES ('0000000000000000000000000B', '  A  Second Note! ');
-- down
-- This step loses the data of: notes_notes
DROP TABLE "notes_notes";
