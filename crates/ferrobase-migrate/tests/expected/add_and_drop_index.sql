-- ferrobase migration, format 1
-- up
DROP INDEX "ix_notes_notes_title";
CREATE INDEX "ix_notes_notes_due_title" ON "notes_notes" ("due", "title");
-- down
DROP INDEX "ix_notes_notes_due_title";
CREATE INDEX "ix_notes_notes_title" ON "notes_notes" ("title");
