-- ferrobase migration, format 1
-- up
CREATE TABLE "_fbtest_runs" (
    "seq" INTEGER NOT NULL,
    "from_seq" INTEGER NOT NULL
) STRICT;
-- down
-- This step loses the data of: _fbtest_runs
DROP TABLE "_fbtest_runs";
