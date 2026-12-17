-- ferrobase migration, format 1
-- up
CREATE TABLE "sqluser_items" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_sqluser_items:_seq" ON "sqluser_items" ("_seq");
-- down
-- This step loses the data of: sqluser_items
DROP TABLE "sqluser_items";
