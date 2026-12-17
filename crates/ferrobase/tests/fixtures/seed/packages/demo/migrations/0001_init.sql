-- ferrobase migration, format 1
-- up
CREATE TABLE "demo_logs" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "file" TEXT CONSTRAINT "ck_demo_logs_file" CHECK (length("file") = 26),
    "text" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_demo_logs:_seq" ON "demo_logs" ("_seq");
CREATE TABLE "demo_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "owner" TEXT REFERENCES "users"("id") ON DELETE SET NULL,
    "stamp" INTEGER CONSTRAINT "ck_demo_notes_stamp" CHECK ("stamp" BETWEEN -9007199254740991 AND 9007199254740991),
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_demo_notes:_seq" ON "demo_notes" ("_seq");
-- down
-- This step loses the data of: demo_logs, demo_notes
-- This step frees the files of: demo/logs.file
DROP TABLE "demo_logs";
DROP TABLE "demo_notes";
