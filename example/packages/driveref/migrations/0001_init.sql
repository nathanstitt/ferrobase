-- ferrobase migration, format 1
-- up
CREATE TABLE "driveref_items" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "body_text" TEXT,
    "doc" TEXT NOT NULL CONSTRAINT "ck_driveref_items_doc" CHECK (length("doc") = 26 AND "doc" GLOB '[0-7]*'),
    "export_inputs" TEXT,
    "export_seq" INTEGER CONSTRAINT "ck_driveref_items_export_seq" CHECK ("export_seq" BETWEEN -9007199254740991 AND 9007199254740991),
    "file" TEXT CONSTRAINT "ck_driveref_items_file" CHECK (length("file") = 26),
    "name" TEXT NOT NULL,
    "owner" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "source" TEXT CONSTRAINT "ck_driveref_items_source" CHECK (length("source") = 26),
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_driveref_items:_seq" ON "driveref_items" ("_seq");
-- down
-- This step loses the data of: driveref_items
-- This step drops the documents of: driveref/items.doc
-- This step frees the files of: driveref/items.file
-- This step frees the files of: driveref/items.source
DROP TABLE "driveref_items";
