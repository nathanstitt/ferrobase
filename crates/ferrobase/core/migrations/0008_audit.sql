-- ferrobase migration, format 1
-- up
CREATE TABLE "audit" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "actor" TEXT,
    "actor_kind" TEXT NOT NULL CONSTRAINT "ck_audit_actor_kind" CHECK ("actor_kind" IN ('user', 'system', 'cli', 'job')),
    "at" INTEGER NOT NULL CONSTRAINT "ck_audit_at" CHECK ("at" BETWEEN -8640000000000000 AND 8640000000000000),
    "changes" TEXT CONSTRAINT "ck_audit_changes" CHECK (json_valid("changes")),
    "collection" TEXT,
    "detail" TEXT CONSTRAINT "ck_audit_detail" CHECK (json_valid("detail")),
    "kind" TEXT,
    "op" TEXT NOT NULL CONSTRAINT "ck_audit_op" CHECK ("op" IN ('create', 'update', 'delete', 'event')),
    "package" TEXT,
    "parent" TEXT,
    "record" TEXT,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_audit:collection,record,at" ON "audit" ("collection", "record", "at");
CREATE INDEX "ix_audit:collection,parent,at" ON "audit" ("collection", "parent", "at");
CREATE INDEX "ix_audit:at,_seq,collection,op" ON "audit" ("at", "_seq", "collection", "op");
CREATE INDEX "ix_audit:collection,at,_seq,id,op" ON "audit" ("collection", "at", "_seq", "id", "op");
CREATE INDEX "ix_audit:actor,at,_seq,collection" ON "audit" ("actor", "at", "_seq", "collection");
CREATE INDEX "ix_audit:kind,at,_seq" ON "audit" ("kind", "at", "_seq");
CREATE INDEX "ix_audit:_seq" ON "audit" ("_seq");
-- down
-- This step loses the data of: audit
DROP TABLE "audit";
