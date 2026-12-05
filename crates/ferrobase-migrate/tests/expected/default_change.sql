-- ferrobase migration, format 1
-- up
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "count" INTEGER NOT NULL DEFAULT 5 CONSTRAINT "ck_notes_notes_count" CHECK ("count" BETWEEN -9007199254740991 AND 9007199254740991),
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "count", "_version", "_seq")
SELECT "id", "count", "_version", "_seq" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");
-- down
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "count" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_notes_notes_count" CHECK ("count" BETWEEN -9007199254740991 AND 9007199254740991),
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "count", "_version", "_seq")
SELECT "id", "count", "_version", "_seq" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");
