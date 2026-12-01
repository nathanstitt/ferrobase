-- ferrobase migration, format 1
-- up
CREATE UNIQUE INDEX "ix_notes_notes:title" ON "notes_notes" ("title");
-- down
DROP INDEX "ix_notes_notes:title";
