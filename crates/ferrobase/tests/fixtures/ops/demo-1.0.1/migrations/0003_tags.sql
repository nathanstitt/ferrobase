-- ferrobase migration, format 1
-- up
CREATE TABLE "demo_tags" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "name" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_demo_tags:_seq" ON "demo_tags" ("_seq");
-- down
-- This step loses the data of: demo_tags
DROP TABLE "demo_tags";
