// The seed fails with `capability_missing` when the package has no grant `sql`. It has no import: the operator
// directories are beside the app, so a package there cannot resolve `@ferrobase/client`.
export default async (ctx) => {
    await ctx.db.sql`SELECT 1 AS n`
}
