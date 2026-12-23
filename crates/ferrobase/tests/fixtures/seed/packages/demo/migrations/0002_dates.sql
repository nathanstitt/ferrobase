-- ferrobase migration, format 1
-- up
ALTER TABLE "demo_notes" ADD COLUMN "anchor" TEXT;
ALTER TABLE "demo_notes" ADD COLUMN "due" INTEGER CONSTRAINT "ck_demo_notes_due" CHECK ("due" BETWEEN -8640000000000000 AND 8640000000000000);
ALTER TABLE "demo_notes" ADD COLUMN "start" TEXT;
-- down
-- This step loses the data of: demo_notes.anchor, demo_notes.due, demo_notes.start
CREATE TABLE "_new_demo_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "owner" TEXT REFERENCES "users"("id") ON DELETE SET NULL,
    "stamp" INTEGER CONSTRAINT "ck_demo_notes_stamp" CHECK ("stamp" BETWEEN -9007199254740991 AND 9007199254740991),
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_demo_notes" ("id", "owner", "stamp", "title", "_version", "_seq")
SELECT "id", "owner", "stamp", "title", "_version", "_seq" FROM "demo_notes";
DROP TABLE "demo_notes";
ALTER TABLE "_new_demo_notes" RENAME TO "demo_notes";
CREATE INDEX "ix_demo_notes:_seq" ON "demo_notes" ("_seq");
