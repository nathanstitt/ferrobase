import pixel from './pixel.png'

// The browser test reads the style that `layout.css` gives, the two images and `public/hello.txt`.
export default function CssPage() {
    return (
        <div>
            <div data-testid="box" className="styled-box imported-rule">
                styled
            </div>
            <img data-testid="pixel" src={pixel} width={8} height={8} />
        </div>
    )
}
