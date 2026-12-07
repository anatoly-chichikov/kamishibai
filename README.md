# kamishibai

<img src="docs/hero/hero.jpg" alt="A manga page in three panels: a student writes at her desk, a cat steps onto the notebook, and she throws up her hands" width="40%" align="left">

When you're learning a language, a new word on its own is gone by next week. It needs a sentence to live in.

**kamishibai** builds a manga scene around the word, ready to study in [Anki](https://apps.ankiweb.net/). You see the situation and hear the sentence, so you learn the word in context.

It runs in your terminal, and an AI agent can use it as a command-line tool.

kamishibai is built for people who do the reps. It can multiply your effort, but it can't replace it. The rest is discipline. Sadly, that part doesn't ship in the .apkg.

<br clear="left">

## Install

On macOS, Linux, or Windows (in Git Bash):

```sh
curl -fsSL https://raw.githubusercontent.com/anatoly-chichikov/kamishibai/main/install.sh | sh
```

Or with Homebrew:

```sh
brew install anatoly-chichikov/tap/kamishibai
```

## Make a deck

One command takes you from a list of words to a finished deck in three steps:

```sh
kamishibai
```

1. **your words**: type or paste the words and phrases you want to learn.
2. **word meanings**: see what each word can mean, and choose the meanings you want.
3. **your cards**: watch each meaning become a card. A card takes about a minute.

![A deck being made in the terminal](docs/tui-states/live/capture.gif)

You get an `.apkg` deck for Anki and a `.pdf` of paper cards to cut and fold.

<p align="center">
  <img src="docs/previews/anki-card-front.jpg" alt="Front of a card in Anki: the picture, the sentence in English, a hint" width="260">
  <img src="docs/previews/anki-card-back.jpg" alt="Back of the same card: audio, the sentence in French, the word, a usage note" width="260">
</p>

The front shows a picture and the sentence in your language. The back gives that sentence in the language you're learning, with audio and a usage note.

See a finished English-to-French deck: [PDF](docs/samples/fr-en.pdf), [Anki deck](docs/samples/fr-en.apkg).

The first run asks for your language and a [Gemini API key](https://aistudio.google.com/apikey). Google bills the requests to that key. See [costs and privacy](https://kamishibai.io/faq/).

## Reliability and control

kamishibai works to make every picture fit its sentence. AI judges check the pictures, and it has up to four tries to get each one right.

AI still makes mistakes, so the last word is yours. Open any card and tell kamishibai what to change, or pick a different tone, sentence type, or level.

## With an AI agent

Every step is also a command, so an AI agent can make decks for you. Tell it to start here:

```sh
kamishibai agent-contract
```

It prints the full instructions for agents, matched to your installed version. The same text is in [llms.txt](llms.txt).

## More

- **Your own sentences.** Write the cards as [a JSON file](docs/cards-json.md) and open it with `kamishibai cards.json`. kamishibai adds the audio and the picture.
- **31 languages, in any pair.** <details><summary>See the list</summary>English, Chinese, Spanish, Japanese, French, German, Korean, Russian, Italian, Portuguese, Hindi, Arabic, Turkish, Polish, Ukrainian, Indonesian, Vietnamese, Thai, Greek, Hebrew, Dutch, Czech, Serbian (Latin script), Georgian, Eastern Armenian, Iranian Persian, Swedish, Romanian, Hungarian, Finnish, and Latin (Classical pronunciation).</details>
- **Your Anki history.** `kamishibai export` saves the Anki decks you choose, with their review history, as one file for the [Kamishibai web app](https://app.kamishibai.io/import). If you press Ctrl+C while it saves, kamishibai tells you how it ended: `export cancelled, nothing saved` or `saved <path>`.
