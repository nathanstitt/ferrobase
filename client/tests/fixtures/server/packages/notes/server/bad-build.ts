// The build identity is read-only.
import { build } from 'ferrobase:server'

build.app.commit = 'x' // error here
