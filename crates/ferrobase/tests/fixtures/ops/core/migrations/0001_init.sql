-- ferrobase migration, format 1
-- up
CREATE TABLE "core_things" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "name" TEXT NOT NULL,
    "parent" TEXT REFERENCES "core_things"("id") ON DELETE SET NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_core_things:_seq" ON "core_things" ("_seq");
-- down
-- This step loses the data of: core_things
DROP TABLE "core_things";
