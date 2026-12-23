-- ferrobase migration, format 1
-- up
CREATE TABLE "crew_log" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "entry" TEXT,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_crew_log:_seq" ON "crew_log" ("_seq");
CREATE TABLE "crew_tasks" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "owner" TEXT REFERENCES "users"("id") ON DELETE SET NULL,
    "title" TEXT,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_crew_tasks:_seq" ON "crew_tasks" ("_seq");
-- down
-- This step loses the data of: crew_log, crew_tasks
DROP TABLE "crew_log";
DROP TABLE "crew_tasks";
