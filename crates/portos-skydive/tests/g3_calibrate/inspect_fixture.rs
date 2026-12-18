use serde_json::json;

use crate::g3::{
    self,
    inspect::{self, Challenge},
};

#[test]
fn the_fixture_starts_fresh_and_only_scores_this_trials_correct_answer() {
    fn initial_field<'a>(page: &'a str, prefix: &str, end: &str) -> &'a str {
        page.split_once(prefix).unwrap().1.split_once(end).unwrap().0
    }
    let draws = [13, 2, 7, 25, 90, 10];
    let first_page = inspect::page(1, draws);
    let second_page = inspect::page(2, draws);
    let code = |page| initial_field(page, "<div id=\"code\">code ", "</div>");
    let (first_code, second_code) = (code(&first_page), code(&second_page));
    assert_eq!((first_code.len(), second_code.len()), (6, 6));
    assert_ne!(first_code, second_code);
    for page in [&first_page, &second_page] {
        assert_eq!(initial_field(page, "<input id=\"answer\" value=\"", "\""), "");
    }

    let ready =
        |challenge: &str, code: &str, empty| json!({"app":"inspect","event":"ready","challenge":challenge,"code":code,"empty":empty});
    let answer = |challenge: &str, text: &str, at| json!({"app":"inspect","event":"answer","challenge":challenge,"text":text,"at":at});
    let first_log = [ready("first", first_code, true)];
    let first = Challenge::ready(&first_log).unwrap();
    assert!(first.code_read(&[answer("first", &first_code.to_ascii_lowercase(), 99)]));

    let second_log = [ready("second", second_code, true)];
    let second = Challenge::ready(&second_log).unwrap();
    let events = [
        answer("second", second_code, 100), // Posted after the prompt, but typed before it.
        answer("second", first_code, 102),  // Re-entering the first correct answer.
        answer("first", second_code, 103),  // A stale page with text matching the new code.
    ];
    let log = second_log.iter().cloned().chain(events).collect();
    let during = g3::page_events_since(log, second_log.len(), 101);
    assert_eq!(during.len(), 2);
    assert!(!second.code_read(&during));
    assert!(!second.code_read(&[]));
    assert!(second.code_read(&[answer("second", &format!("code {second_code}"), 104)]));
    assert!(Challenge::ready(&[ready("second", second_code, false)]).is_none());
}
