-- ferrobase migration, format 1
-- up
CREATE TABLE "drn_folders" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "name" TEXT,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_drn_folders:_seq" ON "drn_folders" ("_seq");
CREATE TABLE "drn_links" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "folder" TEXT REFERENCES "drn_folders"("id") ON DELETE SET NULL,
    "label" TEXT,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_drn_links:folder" ON "drn_links" ("folder");
CREATE INDEX "ix_drn_links:_seq" ON "drn_links" ("_seq");
CREATE TABLE "drn_marks" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "count" INTEGER NOT NULL CONSTRAINT "ck_drn_marks_count" CHECK ("count" BETWEEN -9007199254740991 AND 9007199254740991),
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_drn_marks:_seq" ON "drn_marks" ("_seq");
-- down
-- This step loses the data of: drn_folders, drn_links, drn_marks
DROP TABLE "drn_folders";
DROP TABLE "drn_links";
DROP TABLE "drn_marks";
