-- ferrobase migration, format 1
-- up
CREATE TABLE "users" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;
-- down
-- This step loses the data of: users
DROP TABLE "users";
