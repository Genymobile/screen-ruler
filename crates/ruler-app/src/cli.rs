//! Command-line parsing.
//!
//! Hand-rolled rather than pulling in an argument-parsing crate: the interface
//! is a handful of options, and every dependency avoided is one less thing to keep
//! building on three platforms.

use std::time::Duration;

use ruler_core::edges;
use ruler_core::state::{Mode, MODE_COUNT, SENSITIVITY_MAX};

/// The longest `--delay`, in milliseconds. Ten seconds is ample to open a menu
/// or let an animation end; a longer wait is more likely a typo, such as a
/// value meant in seconds, than a need.
pub const MAX_DELAY_MS: u64 = 10_000;

/// The largest `--threshold-low` or `--threshold-high`, whose smallest is 0.
/// The detector itself takes any `u16`, as the gradient of a hard
/// black-to-white step reaches about 640 once blurred: this cap is the
/// command line's choice, not a limit of Canny.
pub const MAX_THRESHOLD: u16 = 255;

/// Parsed command-line options.
#[derive(Debug, PartialEq)]
pub struct Options {
    /// Starting sensitivity, 0..100.
    pub sensitivity: f32,
    /// Explicit Canny thresholds `(low, high)`, when given on the command
    /// line. The dial cannot represent every pair, so these are kept exactly
    /// and should drive edge detection until the user moves the dial;
    /// `sensitivity` is only the nearest dial position, for display.
    pub thresholds: Option<(u16, u16)>,
    /// Keep the edge map visible for alignment debugging.
    pub debug_edges: bool,
    /// How long to wait before the screen is captured: zero, unless asked.
    pub delay: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            sensitivity: edges::DEFAULT_SENSITIVITY,
            thresholds: None,
            debug_edges: false,
            delay: Duration::ZERO,
        }
    }
}

/// What the caller should do after parsing.
#[derive(Debug, PartialEq)]
pub enum Parsed {
    Run(Options),
    /// Print usage and exit successfully.
    Help,
    /// Print the version and exit successfully.
    Version,
    /// Report a usage error and exit non-zero.
    Error(String),
}

/// The `MODES` block, generated from the mode table rather than transcribed.
///
/// This list is the same one the number keys and the button tooltips come from,
/// so `--help` cannot advertise a mode the app does not have, name it something
/// the tooltip disagrees with, or number it differently.
fn modes_block() -> String {
    let width = Mode::ALL
        .iter()
        .map(|mode| mode.label().chars().count())
        .max()
        .unwrap_or(0);

    Mode::ALL
        .iter()
        .map(|mode| {
            format!(
                "    {}  {:width$}  {}",
                mode.digit(),
                mode.label(),
                mode.hint()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The full `--help` text.
pub fn usage() -> String {
    format!(
        "\
screen-ruler - measure distances between UI edges on any screen

USAGE:
    screen-ruler [OPTIONS]

OPTIONS:
    --sensitivity N        Edge-detection sensitivity, 0-{max_sensitivity} (default: {default}).
                           Higher finds more edges.
    --threshold-low N      Lower Canny threshold, 0-{max_threshold}. Overrides --sensitivity.
    --threshold-high N     Upper Canny threshold, 0-{max_threshold}. Overrides --sensitivity.
    --debug-edge-overlay   Keep the detected edge map visible.
    --delay MS             Wait MS milliseconds, 0-{max_delay}, before taking the
                           screenshot (default: 0), so that a closing launcher
                           can finish, or a menu can be opened, first.
    -h, --help             Show this help.
    -V, --version          Show the version.

MODES (press 1-{last})
{modes}

KEYS
    Click          Copy the measurement and quit (point distance: place A, then B)
    Drag           Select a rectangle (modes 2 and 4), then click or Enter
    Enter          Copy the current selection and quit
    Ctrl+C         Copy the measurement and quit
    Wheel          Adjust the active mode's control; while a guide is
                   being placed, the snap distance
    Tab            Toggle session mode, where measurements stay on screen:
                   click or drag places one, Ctrl+C copies them all as
                   Markdown and quits, Ctrl+Shift+C copies a dragged
                   region, or the clicked screen, as an image with its
                   annotations and quits (Esc cancels), Ctrl+Z or Z undoes,
                   Ctrl+Shift+Z redoes, Tab or Esc leaves it
    G              Place a guide, a line across the screen that snaps to
                   edges, in session mode (entered if need be): G again
                   turns it between vertical and horizontal, a click
                   places it, Esc cancels. A guide is an edge: crosshair
                   rays stop at it and snapping catches it
    Shift          Hold in session mode to measure to guides only: the
                   crosshair and snapping ignore detected edges
    Right-click    In session mode, remove the annotation under the
                   pointer, the latest placed if several are: a rectangle
                   by its outline, a guide or a distance by its line, a
                   point by itself. Ctrl+Z puts it back
    Ctrl           Hold in session mode (Cmd too on macOS) to edit: the
                   live measurement hides, the annotations show their
                   handles, the one under the pointer is highlighted and a
                   click places nothing. Drag a handle, or a guide, to move
                   it: it snaps as when placed, Esc puts it back, Ctrl+Z
                   undoes the move. A rectangle dropped without area goes
                   back; Ctrl+C waits for the drop
    ? or H         Toggle the shortcut overlay
    Esc / Q        Quit; in session mode, Esc leaves the session first
",
        default = edges::DEFAULT_SENSITIVITY,
        max_sensitivity = SENSITIVITY_MAX,
        max_threshold = MAX_THRESHOLD,
        last = MODE_COUNT,
        max_delay = MAX_DELAY_MS,
        modes = modes_block(),
    )
}

/// Every key `App::key` binds, spelled as the README, `--help` and the in-app
/// shortcut help all write it.
///
/// Those three lists are prose, so nothing ties them to the bindings or to
/// each other; tests check that each one names every key here, each list read
/// as a whole, not per mode or per row. The mode digits, 1 to `MODE_COUNT`,
/// are not listed: each list writes them as a range, which is checked on its
/// own. Test-only, because the bindings are matched in `App::key` rather than
/// driven from this list.
#[cfg(test)]
pub const KEYS: &[&str] = &[
    "Enter",
    "Ctrl+C",
    "Ctrl+Shift+C",
    "Tab",
    "?",
    "H",
    "Ctrl+Z",
    "Z",
    "Ctrl+Shift+Z",
    "G",
    "Shift",
    "Ctrl",
    "Esc",
    "Q",
];

/// Whether `text` names `key` as a key of its own, not as part of a longer
/// one: `Z` inside `Ctrl+Z`, or `Esc` inside `Escape`, does not count.
#[cfg(test)]
pub fn names_key(text: &str, key: &str) -> bool {
    let joins = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '+');
    text.match_indices(key).any(|(at, _)| {
        !joins(text[..at].chars().next_back()) && !joins(text[at + key.len()..].chars().next())
    })
}

/// Options that are switches and take no value.
const FLAGS: [&str; 5] = ["-h", "--help", "-V", "--version", "--debug-edge-overlay"];

/// Parses arguments, excluding the program name.
pub fn parse<I, S>(args: I) -> Parsed
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let args: Vec<String> = args.into_iter().map(|a| a.as_ref().to_string()).collect();
    let mut options = Options::default();
    let mut low: Option<u16> = None;
    let mut high: Option<u16> = None;

    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        // Accept both `--flag value` and `--flag=value`.
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (arg, None),
        };

        let mut take_value = |what: &str| -> Result<String, String> {
            if let Some(value) = inline.clone() {
                return Ok(value);
            }
            index += 1;
            args.get(index)
                .cloned()
                .ok_or_else(|| format!("{what} needs a value"))
        };

        // Flags that take no value must not silently swallow one: accepting
        // `--debug-edge-overlay=false` would turn the overlay *on*.
        if inline.is_some() && FLAGS.contains(&name) {
            return Parsed::Error(format!("{name} does not take a value"));
        }

        match name {
            "-h" | "--help" => return Parsed::Help,
            "-V" | "--version" => return Parsed::Version,
            "--debug-edge-overlay" => options.debug_edges = true,
            "--sensitivity" => match take_value("--sensitivity") {
                Ok(value) => match value.parse::<f32>() {
                    Ok(parsed) if (0.0..=SENSITIVITY_MAX).contains(&parsed) => {
                        options.sensitivity = parsed
                    }
                    Ok(parsed) => {
                        return Parsed::Error(format!(
                            "--sensitivity must be 0-{SENSITIVITY_MAX}, got {parsed}"
                        ))
                    }
                    Err(_) => {
                        return Parsed::Error(format!(
                            "--sensitivity expects a number, got '{value}'"
                        ))
                    }
                },
                Err(e) => return Parsed::Error(e),
            },
            "--delay" => {
                let value = match take_value("--delay") {
                    Ok(value) => value,
                    Err(e) => return Parsed::Error(e),
                };
                // One message for every bad value: a negative, a fraction and
                // a number too large to parse are all outside the same range.
                match value.parse::<u64>() {
                    Ok(ms) if ms <= MAX_DELAY_MS => options.delay = Duration::from_millis(ms),
                    _ => {
                        return Parsed::Error(format!(
                            "--delay must be a whole number of milliseconds, \
                             0-{MAX_DELAY_MS}, got '{value}'"
                        ))
                    }
                }
            }
            "--threshold-low" | "--threshold-high" => {
                let value = match take_value(name) {
                    Ok(value) => value,
                    Err(e) => return Parsed::Error(e),
                };
                match value.parse::<u16>() {
                    Ok(parsed) if parsed <= MAX_THRESHOLD => {
                        if name == "--threshold-low" {
                            low = Some(parsed);
                        } else {
                            high = Some(parsed);
                        }
                    }
                    _ => {
                        return Parsed::Error(format!(
                            "{name} must be 0-{MAX_THRESHOLD}, got '{value}'"
                        ));
                    }
                }
            }
            other => return Parsed::Error(format!("unknown option '{other}'")),
        }

        index += 1;
    }

    // Explicit thresholds win, and map back onto the slider so the UI agrees
    // with what was asked for on the command line.
    if low.is_some() || high.is_some() {
        let (default_low, default_high) = edges::sensitivity_to_thresholds(options.sensitivity);
        let low = low.unwrap_or(default_low);
        let high = high.unwrap_or(default_high);
        if high <= low {
            return Parsed::Error(format!(
                "--threshold-high ({high}) must be greater than --threshold-low ({low})"
            ));
        }
        options.sensitivity = edges::thresholds_to_sensitivity(low, high);
        options.thresholds = Some((low, high));
    }

    Parsed::Run(options)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Options {
        match parse(args) {
            Parsed::Run(options) => options,
            other => panic!("expected a run, got {other:?}"),
        }
    }

    #[test]
    fn the_help_text_lists_every_mode_with_its_number_key() {
        let usage = usage();
        for mode in Mode::ALL {
            let line = format!("    {}  {}", mode.digit(), mode.label());
            assert!(usage.contains(&line), "missing {mode:?}:\n{usage}");
            assert!(usage.contains(mode.hint()), "missing hint for {mode:?}");
        }
        assert!(
            usage.contains(&format!("MODES (press 1-{MODE_COUNT})")),
            "{usage}"
        );
    }

    #[test]
    fn the_help_text_lists_the_session_keys() {
        let usage = usage();
        for keys in [
            "Ctrl+C copies them all",
            "Ctrl+Z or Z undoes",
            "Ctrl+Shift+Z redoes",
            "Tab or Esc leaves it",
            "Esc leaves the session first",
        ] {
            assert!(usage.contains(keys), "missing {keys:?}:\n{usage}");
        }
    }

    #[test]
    fn the_help_text_says_a_session_copy_quits() {
        let usage = usage();
        assert!(usage.contains("Markdown and quits"), "{usage}");
    }

    #[test]
    fn the_help_text_names_the_image_export_key() {
        // Read as one line: the sentence wraps in the KEYS block.
        let usage = usage().split_whitespace().collect::<Vec<_>>().join(" ");
        let line = "Ctrl+Shift+C copies a dragged region, or the clicked screen, \
                    as an image with its annotations and quits (Esc cancels)";
        assert!(usage.contains(line), "{usage}");
    }

    #[test]
    fn the_help_text_states_the_real_maximum_delay() {
        let expected = format!("--delay MS             Wait MS milliseconds, 0-{MAX_DELAY_MS},");
        assert!(usage().contains(&expected), "{}", usage());
    }

    /// The `--help` line that describes `option`.
    fn help_line(option: &str) -> String {
        usage()
            .lines()
            .find(|line| line.trim_start().starts_with(option))
            .unwrap_or_else(|| panic!("--help has a {option} line"))
            .to_string()
    }

    #[test]
    fn the_help_text_states_the_real_sensitivity_range() {
        let line = help_line("--sensitivity N");
        let range = format!("sensitivity, 0-{SENSITIVITY_MAX} ");
        assert!(line.contains(&range), "missing {range:?} in {line:?}");
    }

    #[test]
    fn the_help_text_states_the_real_threshold_range() {
        let range = format!("Canny threshold, 0-{MAX_THRESHOLD}.");
        for option in ["--threshold-low N", "--threshold-high N"] {
            let line = help_line(option);
            assert!(line.contains(&range), "missing {range:?} in {line:?}");
        }
    }

    #[test]
    fn the_help_text_states_the_real_default_sensitivity() {
        let expected = format!("(default: {})", edges::DEFAULT_SENSITIVITY);
        assert!(usage().contains(&expected), "{}", usage());
    }

    /// The README, read at build time so that a drift fails `cargo test`.
    const README: &str = include_str!("../../../README.md");

    /// The `## Usage` section of `readme`: a key named only elsewhere on the
    /// page is not documented where users look for it, so it must not satisfy
    /// a test.
    fn usage_section(readme: &str) -> &str {
        readme
            .split("\n## ")
            // `lines` drops the line ending, `\n` or `\r\n`.
            .find(|section| section.lines().next() == Some("Usage"))
            .expect("the README has a Usage section")
    }

    #[test]
    fn the_usage_section_is_found_in_a_crlf_checkout() {
        // Git for Windows checks text out with CRLF line endings by default.
        // Normalised first, so that the test means the same in such a checkout.
        let lf = README.replace("\r\n", "\n");
        let crlf = lf.replace('\n', "\r\n");
        // Trimmed, because the split leaves the `\r` of the section's last
        // line ending behind.
        assert_eq!(
            usage_section(&crlf).replace("\r\n", "\n").trim_end(),
            usage_section(&lf).trim_end()
        );
    }

    #[test]
    fn the_readme_states_the_real_default_sensitivity() {
        // Formatted as `usage()` formats it.
        let row = format!("| `--sensitivity N` | {} |", edges::DEFAULT_SENSITIVITY);
        assert!(usage_section(README).contains(&row), "missing {row:?}");
    }

    /// The README `## Usage` options-table row that describes `option`.
    fn readme_row(option: &str) -> &'static str {
        let start = format!("| `{option}` |");
        usage_section(README)
            .lines()
            .find(|line| line.starts_with(&start))
            .unwrap_or_else(|| panic!("the README has a {option} row"))
    }

    #[test]
    fn the_readme_states_the_real_sensitivity_range() {
        let row = readme_row("--sensitivity N");
        let range = format!("sensitivity, 0–{SENSITIVITY_MAX}.");
        assert!(row.contains(&range), "missing {range:?} in {row:?}");
    }

    #[test]
    fn the_readme_states_the_real_threshold_range() {
        let range = format!("Canny threshold, 0–{MAX_THRESHOLD}.");
        for option in ["--threshold-low N", "--threshold-high N"] {
            let row = readme_row(option);
            assert!(row.contains(&range), "missing {range:?} in {row:?}");
        }
    }

    #[test]
    fn the_readme_states_the_real_maximum_delay() {
        let row = usage_section(README)
            .lines()
            .find(|line| line.starts_with("| `--delay MS` | 0 |"))
            .expect("the README has a --delay row with its default");
        let range = format!("0–{MAX_DELAY_MS}");
        assert!(row.contains(&range), "missing {range:?} in {row:?}");
    }

    #[test]
    fn the_help_text_names_every_bound_key() {
        let usage = usage();
        for key in KEYS {
            assert!(names_key(&usage, key), "missing {key:?}:\n{usage}");
        }
    }

    #[test]
    fn the_readme_names_every_bound_key() {
        let usage = usage_section(README);
        for key in KEYS {
            let key = format!("`{key}`");
            assert!(usage.contains(&key), "missing {key}");
        }
        let digits = format!("`1`–`{MODE_COUNT}`");
        assert!(usage.contains(&digits), "missing {digits}");
    }

    #[test]
    fn a_key_counts_only_as_a_whole_key() {
        assert!(names_key("Ctrl+Z or Z undoes", "Z"));
        assert!(!names_key("Ctrl+Z undoes", "Z"));
        assert!(!names_key("Escape", "Esc"));
        assert!(names_key("? or H", "?"));
        assert!(!names_key("", "Q"));
    }

    fn error(args: &[&str]) -> String {
        match parse(args) {
            Parsed::Error(message) => message,
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[test]
    fn no_arguments_uses_the_defaults() {
        let options = run(&[]);
        assert_eq!(options.sensitivity, edges::DEFAULT_SENSITIVITY);
        assert!(!options.debug_edges);
    }

    #[test]
    fn help_and_version_short_circuit() {
        assert_eq!(parse(["--help"]), Parsed::Help);
        assert_eq!(parse(["-h"]), Parsed::Help);
        assert_eq!(parse(["--version"]), Parsed::Version);
        assert_eq!(parse(["-V"]), Parsed::Version);
        // They win even alongside other arguments.
        assert_eq!(parse(["--sensitivity", "50", "--help"]), Parsed::Help);
    }

    #[test]
    fn sensitivity_accepts_both_argument_forms() {
        assert_eq!(run(&["--sensitivity", "42"]).sensitivity, 42.0);
        assert_eq!(run(&["--sensitivity=42"]).sensitivity, 42.0);
    }

    #[test]
    fn sensitivity_accepts_zero_and_the_maximum() {
        for value in [0.0, SENSITIVITY_MAX] {
            assert_eq!(
                run(&["--sensitivity", &value.to_string()]).sensitivity,
                value
            );
        }
    }

    #[test]
    fn a_sensitivity_above_the_maximum_is_rejected() {
        let value = (SENSITIVITY_MAX + 1.0).to_string();
        assert_eq!(
            error(&["--sensitivity", &value]),
            format!("--sensitivity must be 0-{SENSITIVITY_MAX}, got {value}")
        );
    }

    #[test]
    fn there_is_no_delay_by_default() {
        assert_eq!(run(&[]).delay, Duration::ZERO);
    }

    #[test]
    fn delay_accepts_both_argument_forms_in_milliseconds() {
        assert_eq!(run(&["--delay", "300"]).delay, Duration::from_millis(300));
        assert_eq!(run(&["--delay=300"]).delay, Duration::from_millis(300));
    }

    #[test]
    fn delay_accepts_zero_and_the_maximum() {
        for value in ["0".to_string(), MAX_DELAY_MS.to_string()] {
            assert!(
                matches!(parse(["--delay", &value]), Parsed::Run(_)),
                "rejected {value}"
            );
        }
    }

    /// The message every rejected `--delay` value gets.
    fn bad_delay(value: &str) -> String {
        format!("--delay must be a whole number of milliseconds, 0-{MAX_DELAY_MS}, got '{value}'")
    }

    #[test]
    fn a_delay_above_the_maximum_is_rejected() {
        // The second is too large even to parse.
        for value in [
            (MAX_DELAY_MS + 1).to_string(),
            "99999999999999999999".into(),
        ] {
            assert_eq!(error(&["--delay", &value]), bad_delay(&value));
        }
    }

    #[test]
    fn a_negative_delay_is_rejected() {
        assert_eq!(error(&["--delay", "-5"]), bad_delay("-5"));
        assert_eq!(error(&["--delay=-5"]), bad_delay("-5"));
    }

    #[test]
    fn a_delay_that_is_not_a_whole_number_is_rejected() {
        for value in ["abc", "1.5", ""] {
            assert_eq!(error(&["--delay", value]), bad_delay(value));
        }
    }

    #[test]
    fn a_delay_without_a_value_is_rejected() {
        assert!(error(&["--delay"]).contains("needs a value"));
    }

    #[test]
    fn the_debug_flag_is_recognised() {
        assert!(run(&["--debug-edge-overlay"]).debug_edges);
    }

    #[test]
    fn explicit_thresholds_map_back_onto_the_slider() {
        // The thresholds the default sensitivity gives.
        let options = run(&["--threshold-low", "16", "--threshold-high", "54"]);
        assert!(
            (options.sensitivity - edges::DEFAULT_SENSITIVITY).abs() < 1.0,
            "got {}",
            options.sensitivity
        );
    }

    #[test]
    fn one_threshold_alone_is_combined_with_the_sensitivity_default() {
        let options = run(&["--threshold-low", "5"]);
        assert!(options.sensitivity > 0.0);
        let (_, default_high) = edges::sensitivity_to_thresholds(edges::DEFAULT_SENSITIVITY);
        assert_eq!(options.thresholds, Some((5, default_high)));
    }

    #[test]
    fn a_threshold_at_the_maximum_is_accepted() {
        let maximum = MAX_THRESHOLD.to_string();
        let options = run(&["--threshold-low", "0", "--threshold-high", &maximum]);
        assert_eq!(options.thresholds, Some((0, MAX_THRESHOLD)));
    }

    #[test]
    fn a_threshold_above_the_maximum_is_rejected() {
        let value = (MAX_THRESHOLD + 1).to_string();
        for name in ["--threshold-low", "--threshold-high"] {
            assert_eq!(
                error(&[name, &value]),
                format!("{name} must be 0-{MAX_THRESHOLD}, got '{value}'")
            );
        }
    }

    #[test]
    fn explicit_thresholds_are_kept_exactly() {
        // Regression: the pair used to survive only as a dial position, and
        // 0/1 comes back from the dial as 5/25.
        let options = run(&["--threshold-low", "0", "--threshold-high", "1"]);
        assert_eq!(options.thresholds, Some((0, 1)));
        assert_eq!(run(&[]).thresholds, None);
    }

    #[test]
    fn flags_reject_an_inline_value() {
        assert!(error(&["--debug-edge-overlay=false"]).contains("does not take a value"));
        assert!(error(&["--help=no"]).contains("--help"));
    }

    #[test]
    fn out_of_range_and_malformed_values_are_rejected() {
        assert!(error(&["--sensitivity", "150"]).contains("0-100"));
        assert!(error(&["--sensitivity", "abc"]).contains("expects a number"));
        assert!(error(&["--threshold-low", "999"]).contains("0-255"));
        assert!(error(&["--sensitivity"]).contains("needs a value"));
    }

    #[test]
    fn crossed_thresholds_are_rejected() {
        let message = error(&["--threshold-low", "100", "--threshold-high", "20"]);
        assert!(message.contains("must be greater than"), "{message}");
    }

    #[test]
    fn unknown_options_are_reported_by_name() {
        assert!(error(&["--wat"]).contains("--wat"));
    }
}
