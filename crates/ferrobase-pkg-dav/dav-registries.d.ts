// The registries of the DAV package (spec 9.1 to 9.5). The names of the keys are a public format that apps write.
// The check of `RustPackages::new` reads only the lines of `interface Registries`, which must come after the other types.
declare module 'ferrobase:server' {
    /** One call of `registries.provide` gives one entry. A name of an entry: `^[a-z][a-z0-9-]{0,31}$`, not `inbox` or `outbox`. */
    interface DavCalendarEntry {
        name: string
        parent: {
            /** The address of the collection: `<package>/<name>`. */
            collection: string
            /** A relation to users: the owner's home lists the calendar. */
            owner: string
            members?: { collection: string; parent: string; user: string; color?: string }
            name?: string
            description?: string
            color?: string
            timezone?: string
            order?: string
            /** A soft delete hides the row. */
            deletedAt?: string
        }
        objects: {
            collection: string
            /** The relation to the parent: the scope column. */
            parent: string
            /** A text: the raw `.ics`. */
            raw: string
            /** A text: the index mark. */
            mark: string
            /** A text: the resource name that the client chose. */
            href: string
            deletedAt?: string
            /** A date column: the DTSTAMP of a text that `dav` builds from the index. */
            modified?: string
            index: {
                uid: string
                component: string
                start: string
                end: string
                allDay: string
                recurrenceEnd: string
                summary?: string
                description?: string
                location?: string
                tz?: string
                rrule?: string
                status?: string
                due?: string
                transp?: string
                organizer?: string
            }
        }
        components: ('VEVENT' | 'VTODO')[]
        /** At most 4 top-level paths of 1 segment, 2 to 32 characters. */
        aliases?: string[]
        schedulingDefault?: boolean
    }

    interface DavAddressbookEntry {
        name: string
        parent: {
            collection: string
            owner: string
            members?: { collection: string; parent: string; user: string }
            name?: string
            description?: string
            deletedAt?: string
        }
        objects: {
            collection: string
            parent: string
            /** A text: the raw `.vcf`. */
            raw: string
            mark: string
            href: string
            deletedAt?: string
            /** A date column: the REV of a text that `dav` builds from the index. */
            modified?: string
            index: {
                uid: string
                fullName?: string
                givenName?: string
                familyName?: string
                email?: string
                phone?: string
                org?: string
                title?: string
                note?: string
                kind?: string
            }
        }
        /** The version that `dav` writes when it builds a card from the index. Default `4.0`. */
        versions?: ('3.0' | '4.0')[]
        aliases?: string[]
    }

    interface DavFilesEntry {
        name: string
        items: {
            collection: string
            /** A self relation; empty for a root item. */
            parent: string
            name: string
            /** A bool. */
            folder: string
            /** A file field. */
            file: string
            owner: string
            members?: { collection: string; item: string; user: string }
            /** DELETE sets this date column in place of a delete. */
            deletedAt?: string
            /** A date column: `getlastmodified`. */
            modified?: string
        }
        /** At most 4 top-level paths of 1 segment, 2 to 32 characters. */
        aliases?: string[]
    }

    /**
     * The kind is the registry of the entry, with no `dav.`: `calendars`, `addressbooks` or `files`. `dav` always sends
     * it. The event is `beforeWrite`, `beforeDelete`, `read` or `delivered`.
     */
    interface DavHookInput {
        event: 'beforeWrite' | 'beforeDelete' | 'read' | 'delivered'
        kind: 'calendars' | 'addressbooks' | 'files'
        entry: string
        user: string
        resource?: string | null
        create?: boolean
        index?: Record<string, unknown>
        set?: Record<string, unknown>
        row?: Record<string, unknown>
        method?: string
        uid?: string
        organizer?: string
    }

    type DavHookResult =
        | { ok: true; set?: Record<string, unknown>; index?: Record<string, unknown> }
        | { refuse: { status: 403 | 409 | 507; reason: string } }

    interface Registries {
        'dav.calendars': DavCalendarEntry
        'dav.addressbooks': DavAddressbookEntry
        'dav.files': DavFilesEntry
        'dav.hooks': RegistryFunction<DavHookInput, DavHookResult>
    }
}
