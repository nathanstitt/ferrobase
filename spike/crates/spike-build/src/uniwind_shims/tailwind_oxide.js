// `@tailwindcss/oxide` for QuickJS: the class-name scan runs in Rust.
export class Scanner {
    scan() {
        return JSON.parse(__scan())
    }
}
