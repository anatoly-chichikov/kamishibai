# kamishibai

<img src="docs/hero/hero.jpg" alt="kamishibai hero" width="40%" align="left">

A new word on its own is gone by next week — it needs a sentence to live in. **kamishibai** writes that sentence around every word you're learning and turns it into a card with native-speaker audio and an illustration that makes the word stick. One sentence per word, one card per sentence. You memorize phrases, not flashcards.

Drop the deck into Anki. That's it.

Built for people who actually do the reps: kamishibai multiplies your effort, it doesn't replace it. The rest is discipline — sadly, that part doesn't ship in the .apkg.

> Example Deck (EN→FR): [**PDF**](docs/samples/fr-en.pdf) · [**Anki APKG**](docs/samples/fr-en.apkg)

<br clear="left">

## Three ways to drive it

- **[By hand](#run)** — the TUI walks you from raw words to a finished deck.
- **[Headless](#console)** — a console API for scripts and agents that build decks on the fly; the contract is [llms.txt](llms.txt).
- **[Your own JSON](#bring-your-own-json)** — you write every sentence, kamishibai adds the voice and the picture; [the contract](docs/cards-json.md) covers every field.

## Why kamishibai

1. Spaced repetition turns recognition into recall — the gap between "I've seen this" and "I can use it".
2. Every sentence is written for its word — one sense, your language pair, nothing pulled from a textbook. Phrase by phrase, a language matrix forms in your head.
3. One word in, full card out in about a minute — image, sentence, audio. No 20-minute manual workflow, no quality cut.
4. Natural emotional voice from Gemini. Real intonation, not robotic playback.
5. Designed to look good, especially for manga readers — learning shouldn't feel like a spreadsheet.
6. Bring your own Gemini key — your data, your control.

## Install

Install with the shell installer:

```bash
curl -fsSL https://raw.githubusercontent.com/anatoly-chichikov/kamishibai/main/install.sh | sh
```

Or through Homebrew:

```bash
brew install anatoly-chichikov/tap/kamishibai
```

It runs on macOS, Linux and Windows. Get a Gemini API key from [Google AI Studio](https://aistudio.google.com/apikey) to create cards, and install [Anki](https://apps.ankiweb.net/) to review them. kamishibai is free; Gemini requests made with your key are charged by Google. What that costs and where your words are sent: [questions before installing](https://kamishibai.io/faq/).

## Run

```bash
kamishibai
```

kamishibai asks once — your language and your Gemini key, on the welcome screen — and remembers both. If `GEMINI_API_KEY` is set, the welcome screen offers to load it.

Then three steps:

1. **your words** — type or paste words and phrases, one per line.
2. **word meanings** — see how each word was understood and choose the meanings you want to learn. You can also set the level, A1 to C2, and ask for statements, questions or dialogues.
3. **your cards** — every chosen meaning becomes a card while you watch. Open one to check it; if the sentence is off, say what to change and generate it again.

![demo](docs/tui-states/live/capture.gif)

### What you get

kamishibai writes two files into `Kamishibai` in your Documents folder:

- an `.apkg` deck for Anki ([example](docs/samples/fr-en.apkg))
- a printable `.pdf` of paper cards — four to an A4 page, cut and fold ([example](docs/samples/fr-en.pdf))

The front asks: the illustration, the sentence in your language, a hint. The back answers: the same sentence in the learning language, read by a native voice, with the gloss, IPA, and a usage note — where you'll hear the word, where it's out of place, and one subtlety.

Import the deck into Anki, and the cards look roughly like this on your phone:

<p align="center">
  <img src="docs/previews/anki-card-front.jpg" alt="Anki card front preview" width="260">
  <img src="docs/previews/anki-card-back.jpg" alt="Anki card back preview" width="260">
</p>

## Console

The same flow runs headless, without the TUI:

```bash
kamishibai new --word flâner --word canard   # creates a session; the language is autodetected
kamishibai generate --wait                   # generate + publish, blocking until done
kamishibai result                            # the finished cards + the deck and PDF paths
```

Set your language and Gemini key once — through the TUI's welcome screen or `kamishibai config`.

Building an agent or a script? Its contract ships inside the binary, matched to the installed version:

```bash
kamishibai agent-contract
```

The repository copy is [llms.txt](llms.txt).

## Bring your own JSON

You don't have to let Gemini write the cards. The card format is plain, strict JSON, and kamishibai takes it from anywhere: an LLM you prompt yourself, a script over your reading history, your own hands. Entries land on the cards verbatim — the writing pass is skipped — and kamishibai adds only what JSON can't carry: the audio and the illustration, both generated from the target sentence.

```bash
kamishibai cards.json                                 # review and build in the TUI
kamishibai new --build cards.json --generate --wait   # or headless, in one command
```

Decks round-trip, too: `kamishibai result --json` returns the finished cards in the same schema, ready to edit and feed back in. See [the contract](docs/cards-json.md) for what each field is and where it lands on the card.

## Languages

Thirty-one languages, any two as a pair: English, Chinese, Spanish, Japanese, French, German, Korean, Russian, Italian, Portuguese, Hindi, Arabic, Turkish, Polish, Ukrainian, Indonesian, Vietnamese, Thai, Greek, Hebrew, Dutch, Czech, Serbian (Latin script), Georgian, Eastern Armenian, Iranian Persian, Swedish, Romanian, Hungarian, Finnish and Latin (Classical pronunciation).

Choose your language once. kamishibai writes every translation and explanation in it, then detects what you're learning from each batch: paste French words for a French deck, Japanese words for a Japanese deck. When a word lives in several languages at once, `Ctrl+L` sets the pair for that batch yourself.

Words in your own language work too, mixed right in with the rest — kamishibai translates each one into what you're learning and builds the card from that.

## Take your Anki history to Kamishibai web

`kamishibai export` saves your Anki cards and their reviews as one file for [Kamishibai web](https://app.kamishibai.io/import). Close Anki, then run:

```bash
kamishibai export
```

A guided screen lets you choose the profile and the decks, shows what will be saved, and writes nothing until you confirm. The file lands in Downloads. Anki is only read, never changed, and no Gemini key is needed.

If you press Ctrl+C while it saves, the terminal says how it ended: `export cancelled, nothing saved` or `saved <path>`. Scripts skip the screen with `--save` and `--json`, described in [the console contract](llms.txt).
