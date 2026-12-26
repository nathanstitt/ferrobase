// One instance of `ferrobase:server` for one package (plan 4a-2, ruling 4). Rust stages the natives of the package in a
// private slot of `ferrobase:runtime` before it evaluates this module; `bind` takes them from it one time.
import { bind } from 'ferrobase:runtime'
const api = bind()
export const hooks = api.hooks
export const jobs = api.jobs
export const cron = api.cron
export const registries = api.registries
export const routes = api.routes
export const pages = api.pages
export const rpc = api.rpc
export const channels = api.channels
export const yjs = api.yjs
export const listeners = api.listeners
export const kv = api.kv
export const files = api.files
export const mail = api.mail
export const push = api.push
export const convert = api.convert
export const config = api.config
export const secrets = api.secrets
export const tokens = api.tokens
export const codes = api.codes
export const db = api.db
export const can = api.can
export const authorize = api.authorize
export const auth = api.auth
export const reject = api.reject
export const newId = api.newId
export const jsonBytes = api.jsonBytes
export const log = api.log
export const build = api.build
export const isSameSite = api.isSameSite
export const isAllowedFrameOrigin = api.isAllowedFrameOrigin
export const publicUrl = api.publicUrl
export const __registerMigrationStep = api.__registerMigrationStep
export const __registerSeed = api.__registerSeed
