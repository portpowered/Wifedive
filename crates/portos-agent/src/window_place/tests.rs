use super::*;

/// A 1920x1080 monitor with a 48 px taskbar along its bottom.
const AREA: Rect = Rect { left: 0, top: 0, width: 1920, height: 1032 };

#[test]
fn the_first_open_is_in_the_middle_of_the_work_area() {
    assert_eq!(place((360, 480), AREA, Start::Centre, 1.0), (780, 276));
}

#[test]
fn later_opens_are_in_the_bottom_right_corner_clear_of_the_taskbar() {
    assert_eq!(place((360, 480), AREA, Start::Corner, 1.0), (1920 - 360 - 16, 1032 - 480 - 16));
    // The margin is in logical pixels: twice as many at 200%.
    assert_eq!(place((720, 960), Rect { width: 3840, height: 2064, ..AREA }, Start::Corner, 2.0), (3840 - 720 - 32, 2064 - 960 - 32));
}

#[test]
fn a_work_area_off_the_origin_is_measured_from_its_own_corner() {
    // A second monitor left of the main one, its taskbar along its top.
    let left = Rect { left: -1280, top: 40, width: 1280, height: 984 };
    assert_eq!(place((360, 480), left, Start::Corner, 1.0), (-1280 + 1280 - 360 - 16, 40 + 984 - 480 - 16));
    assert_eq!(place((360, 480), left, Start::Centre, 1.0), (-1280 + 460, 40 + 252));
}

#[test]
fn a_window_bigger_than_the_work_area_keeps_its_top_left_on_it() {
    let small = Rect { left: 0, top: 0, width: 300, height: 200 };
    assert_eq!(place((360, 480), small, Start::Corner, 1.0), (0, 0));
    assert_eq!(place((360, 480), small, Start::Centre, 1.0), (0, 0));
}

#[test]
fn a_spot_partly_off_its_monitor_is_moved_in() {
    assert_eq!(within((1700, 900), (360, 480), AREA), (1560, 552));
    assert_eq!(within((-50, -10), (360, 480), AREA), (0, 0));
    assert_eq!(within((100, 200), (360, 480), AREA), (100, 200), "a spot inside stays");
}

#[test]
fn the_window_is_on_the_monitor_that_shows_its_middle() {
    assert_eq!(middle((1700, 900), (360, 480)), (1880, 1140));
    assert!(AREA.contains(middle((100, 200), (360, 480))));
    assert!(!AREA.contains((1920, 10)), "the right edge is the next monitor's");
    assert!(!AREA.contains((-1, 10)));
}
