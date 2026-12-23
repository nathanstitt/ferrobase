-- ferrobase migration, format 1
-- up
CREATE TABLE "calendar_weeks" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_calendar_weeks:_seq" ON "calendar_weeks" ("_seq");
-- down
-- This step loses the data of: calendar_weeks
DROP TABLE "calendar_weeks";
