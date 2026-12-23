// An entry of `ferrobase.audit` with a member that `AuditDecl` does not have: the server refuses it too.
import { registries } from 'ferrobase:server'

registries.provide('ferrobase.audit', { collection: 'notes', fields: ['title'], owner: 'owner' }) // error here
