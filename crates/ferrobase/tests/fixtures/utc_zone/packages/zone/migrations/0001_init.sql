-- ferrobase migration, format 1
-- up
CREATE TABLE "zone_dates" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "hook" TEXT,
    "seed" TEXT,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_zone_dates:_seq" ON "zone_dates" ("_seq");
-- down
-- This step loses the data of: zone_dates
DROP TABLE "zone_dates";
