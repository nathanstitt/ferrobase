-- ferrobase migration, format 1
-- up
CREATE TABLE "applater_things" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "name" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_applater_things:_seq" ON "applater_things" ("_seq");
-- down
-- This step loses the data of: applater_things
DROP TABLE "applater_things";
