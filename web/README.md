# ferrobase.org

The website of Ferrobase, built with [Astro](https://astro.build).

```bash
pnpm install
pnpm run dev      # local server (the docs search needs a build)
pnpm run check    # type check
pnpm run build    # writes dist/, checks the links, makes the search index
pnpm run preview  # serves dist/
```

## Docs

The docs have no files here. Each `## ` section of the main `README.md` is one page, and `client/README.md` is one page (`src/lib/docs-source.ts`). To change a page, change the README. When you add, rename or remove a section, also change the sidebar in `src/lib/nav.ts`: the build fails when they do not match. A text such as `see "TLS"` becomes a link when a heading has that name.

## Deployment

`.github/workflows/site.yml` builds the site on each pull request that changes it, and deploys it to GitHub Pages from `main`. The DNS records, the custom domain and the Pages settings are in Terraform, in a separate repository. A `CNAME` file has no effect with this type of deployment.
