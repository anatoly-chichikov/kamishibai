# Changelog

## 1.24.0

- Applications that embed the crate can plug their own scene author and their own page rule. Both are experimental.
- `Look::name()` names the scene author and a plugged page rule too. A look with nothing plugged is now `manga-ink+manga-storyboard` instead of `manga-ink`.
- A page plan the CLI cannot read now stays in the attempt archive, as an unreadable scene already did. Some reasons for refusing a scene are worded differently.
- The CLI asks for scenes and pictures in the same words as before, and saved cards stay as they are. Words understood by earlier releases are asked again; existing sessions keep their meanings.

## 1.23.0

- New cards take less time. The voice and the scene are made while the explanation is still being written, and the three checks of a drawn picture run at once. A picture rejected by its first check now also pays for the other two.
- Word meanings are listed more fully, including figurative and colloquial ones, and each explanation starts from the closest everyday word. Words understood by earlier releases are asked again; existing sessions keep their meanings.
- Words that exist in several languages now go to the language you studied last, or to the first one in the list, instead of a random one. The other languages stay one click away.
- Applications that embed the crate keep the strict order of steps and can choose either overlap on its own with `Parts::with_pace`. This is experimental.

## 1.22.0

- Card explanations tell one thought with its reason in each section before any example. The request no longer carries ready-made sample cards. Existing cards keep their explanations.
- Card hints now get to the heart of the word instead of describing the scene. Existing cards keep their hints.
- Remove the experimental `phrases::hints`; `phrases::hint_length` stays.

## 1.21.0

- Use Gemini Helium for text and image inspection and Nano Banana 3 for illustration. Keep Gemini 3.8 Flash TTS for speech and store newly generated visuals in a separate cache revision.
- Preserve finished 1.20.0 illustrations when retrying failed cards and apply Gemini's cache-read rates to reported cached input tokens.

## 1.20.0

- Reworked vocabulary, explanation, scene, and image-review prompts, with a new visual cache revision for future generation.

## 1.19.1

- Escape vocabulary text in Anki decks while preserving note GUIDs for reimports.

## 1.19.0

- New cards show reviewed explanations with the selected meaning first, examples in the reader’s language, and empty sections omitted. Existing cards keep their explanations.
- Card text uses up to six requests per attempt and 24 across four attempts.
- Ctrl+C during Anki history export reports `export cancelled, nothing saved` after cleanup or `saved <path>` if the ZIP was already published.

## 1.18.0

- Add Latin in both language roles with localized examples, report labels, and Latin-script OCR.
- Request restored Classical Latin pronunciation through the existing language profile in metadata and speech prompts.
