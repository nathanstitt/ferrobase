-- ferrobase migration, format 1
-- up
CREATE TABLE "demo_pics" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "image" TEXT CONSTRAINT "ck_demo_pics_image" CHECK (length("image") = 26),
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_demo_pics:_seq" ON "demo_pics" ("_seq");
-- down
-- This step loses the data of: demo_pics
-- This step frees the files of: demo/pics.image
DROP TABLE "demo_pics";
