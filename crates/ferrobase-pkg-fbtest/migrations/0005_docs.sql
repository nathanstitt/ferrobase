-- ferrobase migration, format 1
-- up
CREATE TABLE "fbtest_docs" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "body" TEXT NOT NULL CONSTRAINT "ck_fbtest_docs_body" CHECK (length("body") = 26 AND "body" GLOB '[0-7]*'),
    "mode" TEXT,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_fbtest_docs:_seq" ON "fbtest_docs" ("_seq");
-- down
-- This step loses the data of: fbtest_docs
-- This step drops the documents of: fbtest/docs.body
DROP TABLE "fbtest_docs";
