// The script that a page of another site loads to show a form of this app in a frame:
// `ferrobaseEmbed(container, url)` appends a frame of `url` to `container` and gives it. The frame sends its height
// and its submit with `postMessage`; a message counts only when it comes from the origin of `url` and from the window
// of this frame, so another frame or window of the page cannot size the frame or fake a submit.
const MAX_HEIGHT = 10000

globalThis.ferrobaseEmbed = function ferrobaseEmbed(container, url) {
    const origin = new URL(url).origin
    const frame = document.createElement('iframe')
    frame.src = url
    frame.style.border = '0'
    frame.style.width = '100%'
    globalThis.addEventListener('message', (event) => {
        if (event.origin !== origin || event.source !== frame.contentWindow) return
        const data = event.data
        if (typeof data !== 'object' || data === null) return
        if (data.type === 'ferrobase-form-height') {
            if (typeof data.height !== 'number' || !Number.isFinite(data.height) || data.height <= 0) return
            const height = String(Math.min(Math.ceil(data.height), MAX_HEIGHT))
            frame.style.height = `${height}px`
            frame.dataset.height = height
        } else if (data.type === 'ferrobase-form-submitted' && typeof data.token === 'string') {
            container.dispatchEvent(new CustomEvent('ferrobase-form-submitted', { detail: { type: data.type, token: data.token } }))
        }
    })
    container.append(frame)
    return frame
}
