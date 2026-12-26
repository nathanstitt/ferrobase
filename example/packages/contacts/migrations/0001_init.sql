-- ferrobase migration, format 1
-- up
CREATE TABLE "contacts_books" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "deleted_at" INTEGER CONSTRAINT "ck_contacts_books_deleted_at" CHECK ("deleted_at" BETWEEN -8640000000000000 AND 8640000000000000),
    "description" TEXT,
    "name" TEXT NOT NULL,
    "owner" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_contacts_books:owner" ON "contacts_books" ("owner");
CREATE INDEX "ix_contacts_books:_seq" ON "contacts_books" ("_seq");
CREATE TABLE "contacts_cards" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "book" TEXT NOT NULL REFERENCES "contacts_books"("id") ON DELETE CASCADE,
    "dav_name" TEXT,
    "deleted_at" INTEGER CONSTRAINT "ck_contacts_cards_deleted_at" CHECK ("deleted_at" BETWEEN -8640000000000000 AND 8640000000000000),
    "email" TEXT,
    "family_name" TEXT,
    "full_name" TEXT,
    "given_name" TEXT,
    "kind" TEXT NOT NULL CONSTRAINT "ck_contacts_cards_kind" CHECK ("kind" IN ('individual', 'group')),
    "note" TEXT,
    "org" TEXT,
    "phone" TEXT,
    "title" TEXT,
    "uid" TEXT NOT NULL,
    "updated" INTEGER CONSTRAINT "ck_contacts_cards_updated" CHECK ("updated" BETWEEN -8640000000000000 AND 8640000000000000),
    "vcf" TEXT,
    "vcf_mark" TEXT,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX "ix_contacts_cards:book,dav_name" ON "contacts_cards" ("book", "dav_name");
CREATE INDEX "ix_contacts_cards:book,uid" ON "contacts_cards" ("book", "uid");
CREATE INDEX "ix_contacts_cards:book,full_name" ON "contacts_cards" ("book", "full_name");
CREATE INDEX "ix_contacts_cards:book,email" ON "contacts_cards" ("book", "email");
CREATE INDEX "ix_contacts_cards:_seq" ON "contacts_cards" ("_seq");
CREATE TABLE "contacts_members" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "book" TEXT NOT NULL REFERENCES "contacts_books"("id") ON DELETE CASCADE,
    "role" TEXT NOT NULL CONSTRAINT "ck_contacts_members_role" CHECK ("role" IN ('reader', 'writer')),
    "user" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX "ix_contacts_members:book,user" ON "contacts_members" ("book", "user");
CREATE INDEX "ix_contacts_members:user" ON "contacts_members" ("user");
CREATE INDEX "ix_contacts_members:_seq" ON "contacts_members" ("_seq");
-- down
-- This step loses the data of: contacts_books, contacts_cards, contacts_members
DROP TABLE "contacts_books";
DROP TABLE "contacts_cards";
DROP TABLE "contacts_members";
