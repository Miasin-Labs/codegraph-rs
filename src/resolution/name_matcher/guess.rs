//! The guesses name matching makes, and how often each is right per language.
//!
//! A guess picks a target by its name alone: the call's receiver, if any,
//! has no known type. Its confidence is how often a compiler agreed with it
//! (`tools/resolution-precision`, SCIP oracles, 2026-10): the lower end of
//! the 95% interval of its precision, rounded down to 0.05, so a guess seen
//! a few dozen times does not claim more than it showed. Corpora: Vencord,
//! opentui and anthropic-sdk-typescript (JS/TS); ipykernel and portage
//! (Python); tokio and reqwest (Rust; this repository, the resolver's own
//! test bed, is left out); esbuild and ipatool (Go). A guess wrong more
//! often than right is not made (`None`). Other languages keep the values
//! the strategies always had.

use crate::types::Language;

/// One way of picking a target by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Guess {
    /// The only node named like the call.
    Sole,
    /// The only node named like a method call whose receiver extraction
    /// dropped (`a.b().m()`).
    SoleOnUnknownReceiver,
    /// The only node named like the call, in another language.
    SoleOtherLanguage,
    /// The nearest of several named like the call, in a nearby directory.
    Near,
    /// The nearest of several named like the call, farther away.
    Far,
    /// `Store.get()`: a method of the class the receiver names.
    ClassNamed,
    /// `permissionEngine.check()`: a method of the class the receiver is
    /// named after.
    InstanceNamed,
    /// `x.m()`: the only method named `m`.
    SoleMethod,
    /// `x.m()`: the method `m` whose class shares the most words with `x`.
    WordOverlap,
    /// The only callable named like the call in another case.
    OtherCase,
    /// The same, in another language.
    OtherCaseOtherLanguage,
}

/// How often `guess` is right in `language`; `None` when it is not made.
pub(super) fn confidence(language: Language, guess: Guess) -> Option<f64> {
    use Guess::*;
    let measured = match language {
        // Word overlap 49% (1,106 judged), another case 6% (605).
        Language::Typescript | Language::Tsx | Language::Javascript | Language::Jsx => {
            match guess {
                Sole => Some(0.95),
                Far | ClassNamed | SoleMethod => Some(0.85),
                SoleOtherLanguage | Near | InstanceNamed => Some(0.8),
                SoleOnUnknownReceiver => Some(0.5),
                WordOverlap | OtherCase | OtherCaseOtherLanguage => return None,
            }
        }
        // Word overlap 27% (115), another case 15% (39).
        Language::Python => match guess {
            Sole => Some(0.95),
            SoleOnUnknownReceiver => Some(0.85),
            Near | Far => Some(0.7),
            SoleMethod => Some(0.65),
            ClassNamed => Some(0.5),
            InstanceNamed => Some(0.3),
            WordOverlap | OtherCase | OtherCaseOtherLanguage => return None,
            SoleOtherLanguage => None,
        },
        // Word overlap 53% (98). The sole method was right 98% of the time
        // (167), but 0.9 marks a call typed by its receiver (`rust_call`).
        Language::Rust => match guess {
            SoleMethod => Some(0.85),
            SoleOnUnknownReceiver => Some(0.75),
            InstanceNamed => Some(0.7),
            Sole => Some(0.65),
            Near | Far => Some(0.5),
            WordOverlap | OtherCase | OtherCaseOtherLanguage => return None,
            ClassNamed | SoleOtherLanguage => None,
        },
        // Another case: no judged edge, every one a lowercase namesake of
        // an exported name.
        Language::Go => match guess {
            Sole | SoleOnUnknownReceiver | Near | SoleMethod => Some(0.95),
            ClassNamed | InstanceNamed => Some(0.8),
            WordOverlap => Some(0.7),
            OtherCase | OtherCaseOtherLanguage => return None,
            SoleOtherLanguage | Far => None,
        },
        // `$model->save()` on `UploadFile::save`: the sole same-named method
        // was ~36% right on two Laravel apps, the word-overlap pick ~20% once
        // receivers are typed (hand-sampled, 2026-10).
        Language::Php => match guess {
            SoleMethod | WordOverlap => return None,
            _ => None,
        },
        _ => None,
    };
    Some(measured.unwrap_or(match guess {
        Sole | SoleOnUnknownReceiver => 0.9,
        SoleOtherLanguage => 0.5,
        Near => 0.7,
        Far => 0.4,
        ClassNamed => 0.85,
        InstanceNamed => 0.8,
        SoleMethod => 0.7,
        WordOverlap => 0.65,
        OtherCase => 0.5,
        OtherCaseOtherLanguage => 0.3,
    }))
}
