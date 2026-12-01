// An API route: the web build ignores it with a warning, so its marker is in no web file.
export function GET() {
    return new Response('MARKER_API_ROUTE')
}
