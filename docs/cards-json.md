# Cards JSON

When kamishibai builds a deck from words, Gemini writes every card field for you. But the card format itself is plain JSON, and kamishibai accepts it from anywhere: a prompt to an LLM, a script over your reading history, your own hands. If you want to control every sentence that lands on a card, write this document and hand it over.

A batch built from JSON skips the writing pass entirely. Your text goes onto the cards verbatim; kamishibai adds only the two things JSON can't carry — native-speaker audio and the illustration, both generated from `target.sentence`.

## Feed it in

```bash
kamishibai cards.json                # review and build in the TUI
```

Or headless:

```bash
kamishibai new --build cards.json --json
kamishibai generate --wait --json
kamishibai result --json
```

Importing the JSON is offline and does not need a key. Generation still calls Gemini for audio and illustrations, so it needs `GEMINI_API_KEY` or a key saved with `config --key -`. Finished decks round-trip: `result --json` returns the cards in this same schema, so what comes out can be edited and fed back in.

New sessions write the `.apkg` and PDF under the platform Documents folder's `Kamishibai` directory by default. `--out DIR` has highest priority; `KAMISHIBAI_OUTPUT` is the exact output root when `--out` is absent.

## The document

```json
{
  "entries": [
    {
      "term": "flâner",
      "meaning": "to stroll, to wander aimlessly",
      "pronunciation": "flɑne",
      "transcription": "lə dimɑ̃ʃ ʒɛm flɑne lə lɔ̃ də la sɛn",
      "importance": 6,
      "source": {
        "sentence": "On Sundays I like to stroll along the Seine.",
        "lang": "en",
        "highlight": "stroll",
        "hint": "Walking for the pleasure of it, with nowhere to be.",
        "context": "**Meaning.**\n- strolling: walking with no destination, for the pleasure of it.\n\n**Where you'll hear it.**\nLazy Sunday plans, travel writing, songs about Paris.\n\n**Where it's out of place.**\nWalking somewhere on purpose — that's marcher.\n\n**Subtlety.**\nThe flâneur — the person who does this — came into English from this verb."
      },
      "target": {
        "sentence": "Le dimanche, j'aime flâner le long de la Seine.",
        "lang": "fr"
      }
    }
  ]
}
```

`source` is the language you already know; `target` is the language you're learning. One document is one deck: every entry must carry the same language pair.

## How a card is assembled

The front asks, the back answers:

- **Front**: the illustration, `source.sentence` with `source.highlight` in bold, and `source.hint` beneath it.
- **Back**: the audio, `target.sentence`, then `term` with `pronunciation` and `meaning`, the `importance` score, and `source.context` as a usage note. Anki also shows `transcription` under the sentence.

## Fields

The contract is strict: the content fields below are required, unknown fields are rejected, and every text value must be non-empty. The optional `source.context_format` discriminator is described below.

One field outranks the rest: `target.sentence`. The voice reads it, the illustration is drawn from it, and every other field describes or translates it. Write it first.

| Field | What it is |
| --- | --- |
| `term` | The word being learned, in the exact surface form you want taught — an inflected form stays inflected. Anki lowercases it on the card back; the PDF keeps the exact form. |
| `meaning` | A short gloss of the term in your language. A gloss, not a definition. |
| `pronunciation` | IPA of the term, without slashes or brackets. |
| `transcription` | IPA of the whole `target.sentence`, one space between words. |
| `importance` | Integer 1–10: how core the word is. Display only — it never affects scheduling. |
| `source.sentence` | The example sentence in your language: a faithful translation of `target.sentence`. This is the card front. |
| `source.lang` | Your language code (see below). |
| `source.highlight` | The exact substring of `source.sentence` that corresponds to the term. Bolded on the front, so it must appear in the sentence verbatim. |
| `source.hint` | One short line under the front sentence about what the term means at heart, without giving the term away. |
| `source.context` | A usage note in markdown, revealed on the back: where the word lives, where it's out of place. |
| `source.context_format` | Optional `explanation_v1` for the new explanation rendering. Omit it for legacy rendering; explicit `legacy` is also accepted. Unknown formats are rejected. |
| `target.sentence` | The example sentence in the learning language; it lands on the back of the card. |
| `target.lang` | The learning language code. |

## House style

Validation checks structure, not taste. What makes the fields good is the style kamishibai's own generator follows — match it and hand-written cards sit next to generated ones without a seam:

- `target.sentence` is a natural sentence a native speaker would actually say, using the term in one specific sense. Remember it also drives the audio and the picture: a concrete, visual sentence makes a better card than an abstract one.
- `source.hint` is about the term, not the scene: what a person who says it does, feels, or wants, or what makes the thing itself. The picture and the sentence are already on the front, so the hint does not retell them. Under a dozen words, and never mentioning the term, another learning-language word, or a dictionary definition.
- `source.context` uses the reader's familiar four section headings: meaning, where it occurs, where it does not fit, and nuance, in that order. Empty sections are omitted. Meanings are plain `- head — note` bullets, with the card's meaning first and brighter. Only section headings are bold. Every learning-language phrase uses the reader's quotation marks. An example is a quoted phrase, a blank line, then its translation after `—`; the renderers join those into one block. A common mistake in the nuance includes a short reason. This layout requires `source.context_format: "explanation_v1"`. Exported results preserve that discriminator. Without it, contexts keep their original rendering and note identity, regardless of how their Markdown looks. Generation keeps the existing five-line glossary limit; more than five reviewed meanings or nonempty semicolon-separated translation groups keep the metadata explanation without any explanation request or dropped source meaning.

## Languages

Thirty-one codes, accepted in any case and normalized to uppercase: `EN`, `ZH`, `ES`, `JA`, `FR`, `DE`, `KO`, `RU`, `IT`, `PT`, `HI`, `AR`, `TR`, `PL`, `UK`, `ID`, `VI`, `TH`, `EL`, `HE`, `NL`, `CS`, `SR`, `KA`, `HY`, `FA`, `SV`, `RO`, `HU`, `FI`, `LA`.
