//! Words an artist draws as letters or plans, each with a plain word that keeps the picture.

/// Every word the scene check refuses, beside the one a told scene gets instead.
const LETTERED: [(&str, &str); 40] = [
    ("formula", "problem"),
    ("formulas", "problems"),
    ("equation", "problem"),
    ("equations", "problems"),
    ("notation", "melody"),
    ("notations", "melodies"),
    ("diagram", "sheet"),
    ("diagrams", "sheets"),
    ("chart", "board"),
    ("charts", "boards"),
    ("graph", "board"),
    ("graphs", "boards"),
    ("worksheet", "sheet"),
    ("worksheets", "sheets"),
    ("handwriting", "page"),
    ("handwritten", "folded"),
    ("writing", "working"),
    ("writes", "works"),
    ("write", "work"),
    ("written", "finished"),
    ("scribble", "work"),
    ("scribbles", "works"),
    ("scribbling", "working"),
    ("lettering", "pattern"),
    ("caption", "tag"),
    ("captions", "tags"),
    ("label", "tag"),
    ("labels", "tags"),
    ("legend", "tale"),
    ("legends", "tales"),
    ("numeral", "tick"),
    ("numerals", "ticks"),
    ("glyph", "shape"),
    ("glyphs", "shapes"),
    ("blueprint", "large sheet"),
    ("blueprints", "large sheets"),
    ("floorplan", "large sheet"),
    ("floorplans", "large sheets"),
    ("schematic", "large sheet"),
    ("schematics", "large sheets"),
];

/// Tell whether one lowercase word asks an artist for letters or plans.
#[must_use]
pub(crate) fn lettered(word: &str) -> bool {
    plainer(word).is_some()
}

/// Trim a text and put a plain word in place of every lettered one.
///
/// A negated word goes too, because an artist draws what a text names.
#[must_use]
pub(crate) fn plain(text: &str) -> String {
    text.trim()
        .split_inclusive(apart)
        .map(|piece| {
            let word = piece.trim_end_matches(apart);
            match plainer(word.to_lowercase().as_str()) {
                Some(plain) => format!("{}{}", cased(plain, word), &piece[word.len()..]),
                None => String::from(piece),
            }
        })
        .collect()
}

fn plainer(word: &str) -> Option<&'static str> {
    LETTERED
        .iter()
        .find(|(known, _)| *known == word)
        .map(|(_, plain)| *plain)
}

fn apart(letter: char) -> bool {
    !letter.is_alphanumeric()
}

fn cased(plain: &str, like: &str) -> String {
    let mut letters = plain.chars();
    match letters.next() {
        Some(first) if like.starts_with(char::is_uppercase) => {
            first.to_uppercase().chain(letters).collect()
        }
        _ => String::from(plain),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_word_cannot_be_a_lettered_one() {
        let lettering = LETTERED
            .iter()
            .flat_map(|(_, plain)| plain.split(' '))
            .filter(|word| lettered(word))
            .collect::<Vec<_>>();
        assert_eq!(
            lettering,
            Vec::<&str>::new(),
            "a lettered word was replaced by another one the scene check refuses"
        );
    }

    #[test]
    fn a_lettered_word_cannot_hide_behind_its_case_or_its_neighbours() {
        let texts = [
            "  Captions hang over the chart_table. ",
            "a graph-paper kite, no labels",
            "the scribe's Handwritten note",
            "chartreuse curtains and a paragraph",
        ];
        assert_eq!(
            texts.map(plain),
            [
                "Tags hang over the board_table.",
                "a board-paper kite, no tags",
                "the scribe's Folded note",
                "chartreuse curtains and a paragraph",
            ],
            "a lettered word stayed in a told text or an innocent word was changed"
        );
    }
}
