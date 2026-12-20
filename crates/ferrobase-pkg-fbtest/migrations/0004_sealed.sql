-- ferrobase migration, format 1
-- up
CREATE TABLE "_fbtest_sealed" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "aad" BLOB NOT NULL,
    "value" BLOB
) STRICT;
-- down
-- This step loses the data of: _fbtest_sealed
DROP TABLE "_fbtest_sealed";
