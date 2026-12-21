//! Paid-tier Gemini request cost estimation from response usage metadata.

use crate::session::{CostRecord, GenerationCost};

use super::profile::{HELIUM_MODEL, NANO_BANANA_3_MODEL};
use super::protocol::UsageMetadata;

const GEMINI_HELIUM_INPUT_NANOS: u64 = 1_500;
const GEMINI_HELIUM_CACHED_INPUT_NANOS: u64 = 75;
const GEMINI_HELIUM_OUTPUT_NANOS: u64 = 7_500;
const GEMINI_3_FLASH_INPUT_NANOS: u64 = 1_500;
const GEMINI_3_FLASH_CACHED_INPUT_NANOS: u64 = 150;
const GEMINI_3_FLASH_OUTPUT_NANOS: u64 = 7_500;
const GEMINI_3_5_FLASH_LITE_INPUT_NANOS: u64 = 300;
const GEMINI_3_5_FLASH_LITE_CACHED_INPUT_NANOS: u64 = 30;
const GEMINI_3_5_FLASH_LITE_OUTPUT_NANOS: u64 = 2_500;
const GEMINI_2_5_FLASH_LITE_INPUT_NANOS: u64 = 100;
const GEMINI_2_5_FLASH_LITE_CACHED_INPUT_NANOS: u64 = 10;
const GEMINI_2_5_FLASH_LITE_OUTPUT_NANOS: u64 = 400;
const GEMINI_3_1_FLASH_IMAGE_INPUT_NANOS: u64 = 500;
const GEMINI_3_1_FLASH_IMAGE_OUTPUT_NANOS: u64 = 60_000;
const GEMINI_3_1_FLASH_IMAGE_THINKING_NANOS: u64 = 3_000;
const GEMINI_NANO_BANANA_INPUT_NANOS: u64 = 1_500;
const GEMINI_NANO_BANANA_OUTPUT_NANOS: u64 = 30_000;
const GEMINI_NANO_BANANA_THINKING_NANOS: u64 = 7_500;
const GEMINI_3_1_FLASH_TTS_INPUT_NANOS: u64 = 1_000;
const GEMINI_3_1_FLASH_TTS_OUTPUT_NANOS: u64 = 20_000;
const GEMINI_3_8_FLASH_TTS_INPUT_NANOS: u64 = 1_000;
const GEMINI_3_8_FLASH_TTS_OUTPUT_NANOS: u64 = 18_000;
const GEMINI_3_8_FLASH_LITE_TTS_INPUT_NANOS: u64 = 1_000;
const GEMINI_3_8_FLASH_LITE_TTS_OUTPUT_NANOS: u64 = 12_000;
const GEMINI_3_PROMOTION_END_UTC: i64 = 1_798_761_600;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Rates {
    input_nanos: u64,
    cached_input_nanos: Option<u64>,
    output_nanos: u64,
    thinking_nanos: u64,
}

impl Rates {
    fn priced(self, usage: &UsageMetadata, model: &str) -> CostRecord {
        let input = usage.input.tokens;
        let output = output_tokens(usage);
        let cached = usage.input.cached.min(input);
        let input_cost = (input - cached)
            .saturating_mul(self.input_nanos)
            .saturating_add(
                cached.saturating_mul(self.cached_input_nanos.unwrap_or(self.input_nanos)),
            );
        let output_cost = if usage.candidates_token_count > 0 || usage.thoughts_token_count > 0 {
            usage
                .candidates_token_count
                .saturating_mul(self.output_nanos)
                .saturating_add(
                    usage
                        .thoughts_token_count
                        .saturating_mul(self.thinking_nanos),
                )
        } else {
            output.saturating_mul(self.output_nanos)
        };
        CostRecord::new(
            model,
            1,
            input,
            output,
            usage.total_token_count,
            GenerationCost::from_nanos(input_cost.saturating_add(output_cost)),
        )
    }
}

/// Estimates a response's cost using the paid-tier rates in effect at receipt.
pub(super) fn priced(model: &str, usage: Option<&UsageMetadata>) -> CostRecord {
    priced_at(
        model,
        usage,
        time::OffsetDateTime::now_utc().unix_timestamp(),
    )
}

fn priced_at(model: &str, usage: Option<&UsageMetadata>, timestamp: i64) -> CostRecord {
    match (usage, rates(model, timestamp)) {
        (Some(usage), Some(rates)) => rates.priced(usage, model),
        (Some(usage), None) => CostRecord::new(
            model,
            1,
            usage.input.tokens,
            output_tokens(usage),
            usage.total_token_count,
            GenerationCost::unknown(),
        ),
        (None, _) => CostRecord::unreported(model),
    }
}

fn output_tokens(usage: &UsageMetadata) -> u64 {
    let generated = usage
        .candidates_token_count
        .saturating_add(usage.thoughts_token_count);
    if generated > 0 {
        return generated;
    }
    usage.total_token_count.saturating_sub(usage.input.tokens)
}

fn rates(model: &str, timestamp: i64) -> Option<Rates> {
    let discount = if timestamp < GEMINI_3_PROMOTION_END_UTC {
        2
    } else {
        1
    };
    Some(match model {
        HELIUM_MODEL => Rates {
            input_nanos: GEMINI_HELIUM_INPUT_NANOS,
            cached_input_nanos: Some(GEMINI_HELIUM_CACHED_INPUT_NANOS),
            output_nanos: GEMINI_HELIUM_OUTPUT_NANOS,
            thinking_nanos: GEMINI_HELIUM_OUTPUT_NANOS,
        },
        "gemini-3.8-flash" | "gemini-3.7-flash" | "gemini-3.6-flash" | "gemini-3.5-flash" => {
            Rates {
                input_nanos: GEMINI_3_FLASH_INPUT_NANOS / discount,
                cached_input_nanos: Some(GEMINI_3_FLASH_CACHED_INPUT_NANOS / discount),
                output_nanos: GEMINI_3_FLASH_OUTPUT_NANOS / discount,
                thinking_nanos: GEMINI_3_FLASH_OUTPUT_NANOS / discount,
            }
        }
        "gemini-3.5-flash-lite" => Rates {
            input_nanos: GEMINI_3_5_FLASH_LITE_INPUT_NANOS,
            cached_input_nanos: Some(GEMINI_3_5_FLASH_LITE_CACHED_INPUT_NANOS),
            output_nanos: GEMINI_3_5_FLASH_LITE_OUTPUT_NANOS,
            thinking_nanos: GEMINI_3_5_FLASH_LITE_OUTPUT_NANOS,
        },
        "gemini-2.5-flash-lite" => Rates {
            input_nanos: GEMINI_2_5_FLASH_LITE_INPUT_NANOS,
            cached_input_nanos: Some(GEMINI_2_5_FLASH_LITE_CACHED_INPUT_NANOS),
            output_nanos: GEMINI_2_5_FLASH_LITE_OUTPUT_NANOS,
            thinking_nanos: GEMINI_2_5_FLASH_LITE_OUTPUT_NANOS,
        },
        "gemini-3.1-flash-image-preview" | "gemini-3.1-flash-image" => Rates {
            input_nanos: GEMINI_3_1_FLASH_IMAGE_INPUT_NANOS,
            cached_input_nanos: None,
            output_nanos: GEMINI_3_1_FLASH_IMAGE_OUTPUT_NANOS,
            thinking_nanos: GEMINI_3_1_FLASH_IMAGE_THINKING_NANOS,
        },
        "gemini-nano-banana-2.1" | NANO_BANANA_3_MODEL => Rates {
            input_nanos: GEMINI_NANO_BANANA_INPUT_NANOS,
            cached_input_nanos: None,
            output_nanos: GEMINI_NANO_BANANA_OUTPUT_NANOS,
            thinking_nanos: GEMINI_NANO_BANANA_THINKING_NANOS,
        },
        "gemini-3.1-flash-tts-preview" => Rates {
            input_nanos: GEMINI_3_1_FLASH_TTS_INPUT_NANOS,
            cached_input_nanos: None,
            output_nanos: GEMINI_3_1_FLASH_TTS_OUTPUT_NANOS,
            thinking_nanos: GEMINI_3_1_FLASH_TTS_OUTPUT_NANOS,
        },
        "gemini-3.8-flash-tts" => Rates {
            input_nanos: GEMINI_3_8_FLASH_TTS_INPUT_NANOS / discount,
            cached_input_nanos: None,
            output_nanos: GEMINI_3_8_FLASH_TTS_OUTPUT_NANOS / discount,
            thinking_nanos: GEMINI_3_8_FLASH_TTS_OUTPUT_NANOS / discount,
        },
        "gemini-3.8-flash-lite-tts" => Rates {
            input_nanos: GEMINI_3_8_FLASH_LITE_TTS_INPUT_NANOS / discount,
            cached_input_nanos: None,
            output_nanos: GEMINI_3_8_FLASH_LITE_TTS_OUTPUT_NANOS / discount,
            thinking_nanos: GEMINI_3_8_FLASH_LITE_TTS_OUTPUT_NANOS / discount,
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gemini::protocol::InputUsage;

    #[test]
    fn unknown_model_usage_cannot_be_reported_as_free_generation() {
        let usage = UsageMetadata {
            input: InputUsage {
                tokens: 137,
                cached: 0,
            },
            candidates_token_count: 59,
            thoughts_token_count: 11,
            total_token_count: 207,
        };
        assert_eq!(
            serde_json::to_value(priced("custom-unpriced-model", Some(&usage)))
                .expect("usage must encode"),
            serde_json::json!({"model": "custom-unpriced-model", "requests": 1, "input_tokens": 137, "output_tokens": 70, "total_tokens": 207, "cost": {"nanos": 0, "incomplete": true}}),
            "an unpriced model erased real usage or claimed a measured zero-dollar request"
        );
    }

    #[test]
    fn helium_cache_usage_cannot_charge_cached_tokens_at_the_full_input_rate() {
        let usage: UsageMetadata = serde_json::from_value(serde_json::json!({
            "promptTokenCount": 5487,
            "cachedContentTokenCount": 3430,
            "candidatesTokenCount": 1424,
            "thoughtsTokenCount": 954,
            "totalTokenCount": 7865
        }))
        .expect("the recorded usage must decode");
        assert_eq!(
            priced(HELIUM_MODEL, Some(&usage)),
            CostRecord::new(
                HELIUM_MODEL,
                1,
                5487,
                2378,
                7865,
                GenerationCost::from_nanos(21_177_750),
            ),
            "Helium lost input tokens or billed cache hits at the uncached input rate"
        );
    }

    #[test]
    fn cached_input_follows_each_models_standard_rate_and_its_promotion_boundary() {
        let usage = UsageMetadata {
            input: InputUsage {
                tokens: 137,
                cached: 89,
            },
            candidates_token_count: 0,
            thoughts_token_count: 0,
            total_token_count: 137,
        };
        let models = [
            ("gemini-helium", [78_675, 78_675]),
            ("gemini-3.8-flash", [42_675, 85_350]),
            ("gemini-3.7-flash", [42_675, 85_350]),
            ("gemini-3.6-flash", [42_675, 85_350]),
            ("gemini-3.5-flash", [42_675, 85_350]),
            ("gemini-3.5-flash-lite", [17_070, 17_070]),
            ("gemini-2.5-flash-lite", [5_690, 5_690]),
            ("gemini-nano-banana-3", [205_500, 205_500]),
        ];
        let costs = models.map(|(model, _)| {
            [1_798_761_599, 1_798_761_600]
                .map(|timestamp| priced_at(model, Some(&usage), timestamp).cost().nanos())
        });
        assert_eq!(
            costs,
            models.map(|(_, costs)| costs),
            "one or more models applied the wrong Standard rate to cached input"
        );
    }

    #[test]
    fn helium_usage_includes_input_output_and_thinking_at_standard_rates() {
        let usage = UsageMetadata {
            input: InputUsage {
                tokens: 137,
                cached: 0,
            },
            candidates_token_count: 29,
            thoughts_token_count: 43,
            total_token_count: 209,
        };
        assert_eq!(
            priced("gemini-helium", Some(&usage)).cost(),
            GenerationCost::from_nanos(745_500),
            "Helium usage lost input, output or thinking charges"
        );
    }

    #[test]
    fn nano_banana_three_usage_prices_the_image_and_thinking_separately() {
        let usage = UsageMetadata {
            input: InputUsage {
                tokens: 179,
                cached: 0,
            },
            candidates_token_count: 1_120,
            thoughts_token_count: 317,
            total_token_count: 1_616,
        };
        assert_eq!(
            priced("gemini-nano-banana-3", Some(&usage)).cost(),
            GenerationCost::from_nanos(36_246_000),
            "Nano Banana 3 lost its distinct input, image and thinking charges"
        );
    }

    #[test]
    fn three_eight_flash_cannot_drop_input_output_or_thinking_costs() {
        let usage = UsageMetadata {
            input: InputUsage {
                tokens: 137,
                cached: 0,
            },
            candidates_token_count: 29,
            thoughts_token_count: 43,
            total_token_count: 209,
        };
        let cost = priced_at("gemini-3.8-flash", Some(&usage), 1_798_761_599);
        assert_eq!(
            (cost.model(), cost.requests(), cost.cost().nanos()),
            ("gemini-3.8-flash", 1, 372_750),
            "Gemini 3.8 Flash lost its model attribution or current Standard input, visible output, and thinking rates"
        );
    }

    #[test]
    fn three_eight_flash_uses_full_rates_from_january_2027() {
        let usage = UsageMetadata {
            input: InputUsage {
                tokens: 137,
                cached: 0,
            },
            candidates_token_count: 29,
            thoughts_token_count: 43,
            total_token_count: 209,
        };
        assert_eq!(
            priced_at("gemini-3.8-flash", Some(&usage), 1_798_761_600).cost(),
            GenerationCost::from_nanos(745_500),
            "Gemini 3.8 Flash kept its temporary discount after December 2026"
        );
    }

    #[test]
    fn three_seven_flash_uses_its_standard_text_rates() {
        let usage = UsageMetadata {
            input: InputUsage {
                tokens: 100,
                cached: 0,
            },
            candidates_token_count: 20,
            thoughts_token_count: 30,
            total_token_count: 150,
        };
        assert_eq!(
            priced_at("gemini-3.7-flash", Some(&usage), 1_798_761_599)
                .cost()
                .nanos(),
            262_500,
            "Gemini 3.7 Flash pricing drifted from its current Standard rates"
        );
    }

    #[test]
    fn flash_text_usage_prices_input_output_and_thinking_tokens() {
        let usage = UsageMetadata {
            input: InputUsage {
                tokens: 100,
                cached: 0,
            },
            candidates_token_count: 20,
            thoughts_token_count: 30,
            total_token_count: 150,
        };
        assert_eq!(
            priced_at("gemini-3.6-flash", Some(&usage), 1_798_761_600)
                .cost()
                .nanos(),
            525_000,
            "flash text pricing must apply the current paid-tier rates to visible and thinking tokens"
        );
    }

    #[test]
    fn image_usage_prices_generated_image_tokens() {
        let usage = UsageMetadata {
            input: InputUsage {
                tokens: 200,
                cached: 0,
            },
            candidates_token_count: 1_120,
            thoughts_token_count: 500,
            total_token_count: 1_820,
        };
        assert_eq!(
            priced("gemini-3.1-flash-image", Some(&usage))
                .cost()
                .dollars(),
            "$.0688",
            "image pricing must price generated image and thinking tokens at their distinct rates"
        );
    }

    #[test]
    fn nano_banana_2_1_usage_cannot_inherit_the_previous_image_rates() {
        let usage = UsageMetadata {
            input: InputUsage {
                tokens: 200,
                cached: 0,
            },
            candidates_token_count: 1_120,
            thoughts_token_count: 500,
            total_token_count: 1_820,
        };
        assert_eq!(
            priced("gemini-nano-banana-2.1", Some(&usage))
                .cost()
                .nanos(),
            37_650_000,
            "Nano Banana 2.1 lost its own input, image-output, or thinking rate"
        );
    }

    #[test]
    fn flash_lite_usage_prices_low_cost_scene_features() {
        let usage = UsageMetadata {
            input: InputUsage {
                tokens: 1_000,
                cached: 0,
            },
            candidates_token_count: 200,
            thoughts_token_count: 300,
            total_token_count: 1_500,
        };
        assert_eq!(
            priced("gemini-3.5-flash-lite", Some(&usage)).cost().nanos(),
            1_550_000,
            "Flash Lite feature pricing drifted from the current paid-tier rates"
        );
    }

    #[test]
    fn two_five_flash_lite_prices_multimodal_recall_review() {
        let usage = UsageMetadata {
            input: InputUsage {
                tokens: 536,
                cached: 0,
            },
            candidates_token_count: 76,
            thoughts_token_count: 0,
            total_token_count: 612,
        };
        assert_eq!(
            priced("gemini-2.5-flash-lite", Some(&usage)).cost().nanos(),
            84_000,
            "Gemini 2.5 Flash-Lite recall pricing drifted from the paid-tier rates"
        );
    }

    #[test]
    fn tts_usage_prices_audio_output_tokens() {
        let usage = UsageMetadata {
            input: InputUsage {
                tokens: 300,
                cached: 0,
            },
            candidates_token_count: 500,
            thoughts_token_count: 0,
            total_token_count: 800,
        };
        assert_eq!(
            priced("gemini-3.1-flash-tts-preview", Some(&usage))
                .cost()
                .nanos(),
            10_300_000,
            "tts pricing must apply text input and audio output token rates"
        );
    }

    #[test]
    fn three_eight_tts_cannot_end_its_promotion_before_2027_utc() {
        let usage = UsageMetadata {
            input: InputUsage {
                tokens: 137,
                cached: 0,
            },
            candidates_token_count: 59,
            thoughts_token_count: 0,
            total_token_count: 196,
        };
        assert_eq!(
            priced_at("gemini-3.8-flash-tts", Some(&usage), 1_798_761_599)
                .cost()
                .total(),
            Some(599_500),
            "Gemini 3.8 Flash TTS lost its promotional rates before midnight UTC on January 1, 2027"
        );
    }

    #[test]
    fn three_eight_tts_cannot_keep_promotional_rates_in_2027() {
        let usage = UsageMetadata {
            input: InputUsage {
                tokens: 137,
                cached: 0,
            },
            candidates_token_count: 59,
            thoughts_token_count: 0,
            total_token_count: 196,
        };
        assert_eq!(
            priced_at("gemini-3.8-flash-tts", Some(&usage), 1_798_761_600)
                .cost()
                .total(),
            Some(1_199_000),
            "Gemini 3.8 Flash TTS retained promotional rates at midnight UTC on January 1, 2027"
        );
    }

    #[test]
    fn three_eight_lite_tts_cannot_end_its_promotion_before_2027_utc() {
        let usage = UsageMetadata {
            input: InputUsage {
                tokens: 137,
                cached: 0,
            },
            candidates_token_count: 59,
            thoughts_token_count: 0,
            total_token_count: 196,
        };
        assert_eq!(
            priced_at("gemini-3.8-flash-lite-tts", Some(&usage), 1_798_761_599)
                .cost()
                .total(),
            Some(422_500),
            "Gemini 3.8 Flash-Lite TTS lost its promotional rates before midnight UTC on January 1, 2027"
        );
    }

    #[test]
    fn three_eight_lite_tts_cannot_keep_promotional_rates_in_2027() {
        let usage = UsageMetadata {
            input: InputUsage {
                tokens: 137,
                cached: 0,
            },
            candidates_token_count: 59,
            thoughts_token_count: 0,
            total_token_count: 196,
        };
        assert_eq!(
            priced_at("gemini-3.8-flash-lite-tts", Some(&usage), 1_798_761_600)
                .cost()
                .total(),
            Some(845_000),
            "Gemini 3.8 Flash-Lite TTS retained promotional rates at midnight UTC on January 1, 2027"
        );
    }

    #[test]
    fn missing_usage_metadata_preserves_the_request_without_inventing_a_price() {
        assert_eq!(
            serde_json::to_value(priced("gemini-3.6-flash", None))
                .expect("unreported request must encode"),
            serde_json::json!({"model":"gemini-3.6-flash", "requests":1, "input_tokens":0, "output_tokens":0, "total_tokens":0, "cost":{"nanos":0,"incomplete":true}, "missing_usage":true}),
            "missing Gemini usage metadata erased a real request or claimed a zero-dollar price"
        );
    }
}
