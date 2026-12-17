-- ferrobase migration, format 1
-- up
CREATE TABLE "nodown_marks" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "label" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_nodown_marks:_seq" ON "nodown_marks" ("_seq");
