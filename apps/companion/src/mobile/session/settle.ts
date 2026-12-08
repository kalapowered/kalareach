/**
 * How long a control that has just taken a slot takes no press, in milliseconds.
 *
 * Send and Stop stand in one place and change it between them as the host answers a send: a second
 * tap that was meant for the control that stood there a moment ago must not land on the one that
 * stands there now. A press that began before this time has passed since the change commits nothing.
 */
export const SETTLE_MS = 500

/**
 * How long a press that has ended waits for its click, in milliseconds, before its record is dropped, and how
 * long a long press that owned its click keeps the mark that swallows it.
 *
 * It is longer than the longest time that a platform lets pass between the release of a press and the
 * click that it makes, so the click of a press is always met by the record of that press: a click that came
 * after its record was gone would read as an activation that no pointer made, and would commit a press whose
 * control changed under the finger. A press whose click never comes (the finger slid off, or the engine makes
 * none) leaves no record behind it after this time, or at the next pointer's or key's start anywhere, which
 * is never before its click.
 */
export const CLICK_WAIT_MS = 1000
