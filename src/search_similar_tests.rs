//! The score of a cosine distance (search_similar.rs).
use super::*;

#[test]
fn the_score_is_one_minus_the_distance_clamped_and_rounded() {
    assert_eq!(score(0.0), 1.0);
    assert_eq!(score(0.157_94), 0.8421);
    assert_eq!(score(0.157_96), 0.842);
    assert_eq!(score(1.0), 0.0);
    // A distance over 1 is a negative cosine: the score stays at 0.
    assert_eq!(score(1.7), 0.0);
    assert_eq!(score(-0.000_01), 1.0);
}
