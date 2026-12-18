-- ferrobase migration, format 1
-- up
CREATE TABLE "demo_items" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_demo_items:_seq" ON "demo_items" ("_seq");
-- down
-- This step loses the data of: demo_items
DROP TABLE "demo_items";
