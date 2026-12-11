import { aboutText } from '../lib/only-about'

export default function About() {
    return <p data-testid="about">{aboutText()}</p>
}
