use super::*;

#[test]
fn a_listing_is_shown_again_after_the_minimum_or_three_render_times() {
    let ended = Instant::now();
    let ms = Duration::from_millis;
    // A quick render: the minimum interval counts.
    assert_eq!(chunk_render_delay(ended, ms(5), ended), ms(100));
    assert_eq!(chunk_render_delay(ended, ms(5), ended + ms(60)), ms(40));
    assert_eq!(chunk_render_delay(ended, ms(5), ended + ms(100)), ms(0));
    // A slow render of a big listing: the window gets two thirds of the time.
    assert_eq!(chunk_render_delay(ended, ms(400), ended), ms(1200));
    assert_eq!(chunk_render_delay(ended, ms(400), ended + ms(5000)), ms(0));
}
