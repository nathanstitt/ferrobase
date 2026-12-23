-- ferrobase migration, format 1
-- up
CREATE TABLE "calendar_calendars" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "color" TEXT,
    "deleted_at" INTEGER CONSTRAINT "ck_calendar_calendars_deleted_at" CHECK ("deleted_at" BETWEEN -8640000000000000 AND 8640000000000000),
    "description" TEXT,
    "name" TEXT NOT NULL,
    "owner" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "sort" INTEGER CONSTRAINT "ck_calendar_calendars_sort" CHECK ("sort" BETWEEN -9007199254740991 AND 9007199254740991),
    "timezone" TEXT,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_calendar_calendars:owner" ON "calendar_calendars" ("owner");
CREATE INDEX "ix_calendar_calendars:_seq" ON "calendar_calendars" ("_seq");
CREATE TABLE "calendar_events" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "all_day" INTEGER NOT NULL CONSTRAINT "ck_calendar_events_all_day" CHECK ("all_day" IN (0, 1)),
    "busy_status" TEXT,
    "calendar" TEXT NOT NULL REFERENCES "calendar_calendars"("id") ON DELETE CASCADE,
    "dav_name" TEXT,
    "deleted_at" INTEGER CONSTRAINT "ck_calendar_events_deleted_at" CHECK ("deleted_at" BETWEEN -8640000000000000 AND 8640000000000000),
    "description" TEXT,
    "due" INTEGER CONSTRAINT "ck_calendar_events_due" CHECK ("due" BETWEEN -8640000000000000 AND 8640000000000000),
    "ends" INTEGER NOT NULL CONSTRAINT "ck_calendar_events_ends" CHECK ("ends" BETWEEN -8640000000000000 AND 8640000000000000),
    "ical_uid" TEXT NOT NULL,
    "ics" TEXT,
    "ics_mark" TEXT,
    "kind" TEXT NOT NULL CONSTRAINT "ck_calendar_events_kind" CHECK ("kind" IN ('VEVENT', 'VTODO')),
    "location" TEXT,
    "organizer_email" TEXT,
    "recurrence" TEXT,
    "recurrence_end" INTEGER CONSTRAINT "ck_calendar_events_recurrence_end" CHECK ("recurrence_end" BETWEEN -8640000000000000 AND 8640000000000000),
    "start" INTEGER NOT NULL CONSTRAINT "ck_calendar_events_start" CHECK ("start" BETWEEN -8640000000000000 AND 8640000000000000),
    "status" TEXT,
    "timezone" TEXT,
    "title" TEXT,
    "updated" INTEGER CONSTRAINT "ck_calendar_events_updated" CHECK ("updated" BETWEEN -8640000000000000 AND 8640000000000000),
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_calendar_events:calendar,start" ON "calendar_events" ("calendar", "start");
CREATE UNIQUE INDEX "ix_calendar_events:calendar,dav_name" ON "calendar_events" ("calendar", "dav_name");
CREATE INDEX "ix_calendar_events:calendar,ical_uid" ON "calendar_events" ("calendar", "ical_uid");
CREATE INDEX "ix_calendar_events:_seq" ON "calendar_events" ("_seq");
CREATE TABLE "calendar_members" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "calendar" TEXT NOT NULL REFERENCES "calendar_calendars"("id") ON DELETE CASCADE,
    "color" TEXT,
    "role" TEXT NOT NULL CONSTRAINT "ck_calendar_members_role" CHECK ("role" IN ('reader', 'writer')),
    "user" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX "ix_calendar_members:calendar,user" ON "calendar_members" ("calendar", "user");
CREATE INDEX "ix_calendar_members:user" ON "calendar_members" ("user");
CREATE INDEX "ix_calendar_members:_seq" ON "calendar_members" ("_seq");
-- down
-- This step loses the data of: calendar_calendars, calendar_events, calendar_members
DROP TABLE "calendar_calendars";
DROP TABLE "calendar_events";
DROP TABLE "calendar_members";
