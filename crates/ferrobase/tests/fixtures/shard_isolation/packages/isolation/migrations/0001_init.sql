-- ferrobase migration, format 1
-- up
CREATE TABLE "isolation_items" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_isolation_items:_seq" ON "isolation_items" ("_seq");
-- down
-- This step loses the data of: isolation_items
DROP TABLE "isolation_items";
