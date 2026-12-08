/**
 * How long a control that has just taken a slot takes no press, in milliseconds.
 *
 * Send and Stop stand in one place and change it between them as the host answers a send: a second
 * tap that was meant for the control that stood there a moment ago must not land on the one that
 * stands there now. A press that began before this time has passed since the change commits nothing.
 */
export const SETTLE_MS = 500
