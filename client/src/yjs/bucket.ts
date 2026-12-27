// The pace of the binary frames of one connection (ruling 74). The server counts each binary frame of a socket against
// `yjs.ratePerSecond` with a burst of `yjs.rateBurst`; a chunked transfer that goes past it loses a chunk and starts
// again, with no end for a transfer of more chunks than the burst.

// A token is 1000 units: the refill of a whole millisecond is then an integer for each rate.
const TOKEN = 1000

export class TokenBucket {
    private readonly rate: number
    private readonly capacity: number
    private units: number
    private at: number

    constructor(ratePerSecond: number, burst: number, now: number) {
        this.rate = ratePerSecond
        this.capacity = burst * TOKEN
        this.units = this.capacity
        this.at = now
    }

    /** Counts a frame that goes out without a wait. */
    spend(now: number): void {
        this.refill(now)
        this.units = Math.max(0, this.units - TOKEN)
    }

    /** Takes a token and gives 0; with none, gives the milliseconds until there is one. */
    take(now: number): number {
        this.refill(now)
        if (this.units < TOKEN) {
            return Math.ceil((TOKEN - this.units) / this.rate)
        }
        this.units -= TOKEN
        return 0
    }

    private refill(now: number): void {
        this.units = Math.min(this.capacity, this.units + Math.max(0, now - this.at) * this.rate)
        this.at = now
    }
}
