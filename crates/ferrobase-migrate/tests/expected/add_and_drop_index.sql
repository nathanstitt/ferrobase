-- ferrobase migration, format 1
-- up
DROP INDEX "ix_notes_notes:title";
CREATE INDEX "ix_notes_notes:due,title" ON "notes_notes" ("due", "title");
-- down
DROP INDEX "ix_notes_notes:due,title";
CREATE INDEX "ix_notes_notes:title" ON "notes_notes" ("title");
