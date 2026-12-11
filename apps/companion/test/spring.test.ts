/**
 * What a spring does on a clock, a frame schedule and a timer that each case holds itself.
 *
 * No case waits on a real timer: a frame or a timer is called when the case says so, and a case that
 * hands out frames hands out a fixed number of them.
 */

import { describe, expect, it } from 'vitest'

import { animateSpring, SHEET_SPRING, stepSpring, type Animation, type Spring } from '../src/motion'

interface Frame {
  readonly call: (time: number) => void
  ran: boolean
  cancelled: boolean
}

interface Timer {
  readonly run: () => void
  readonly delay: number
  cancelled: boolean
}

interface Shown {
  readonly value: number
  readonly velocity: number
}

interface Run {
  readonly animation: Animation
  readonly frames: Frame[]
  readonly timers: Timer[]
  readonly shown: Shown[]
  readonly finished: () => number
}

/** A spring from rest toward 400 px unless the case says otherwise, with every call recorded. */
function start(options: { from?: number; velocity?: number; to?: number; spring?: Spring } = {}): Run {
  const frames: Frame[] = []
  const timers: Timer[] = []
  const shown: Shown[] = []
  let done = 0
  const animation = animateSpring({
    from: options.from ?? 0,
    velocity: options.velocity ?? 0,
    to: options.to ?? 400,
    spring: options.spring,
    onFrame: (value, velocity) => {
      shown.push({ value, velocity })
    },
    onDone: () => {
      done += 1
    },
    schedule: (callback) => {
      const frame: Frame = {
        call: (time) => {
          frame.ran = true
          callback(time)
        },
        ran: false,
        cancelled: false
      }
      frames.push(frame)
      return frames.length - 1
    },
    cancel: (handle) => {
      const frame = frames[handle]
      if (frame) frame.cancelled = true
    },
    wait: (callback, delay) => {
      const timer: Timer = { run: callback, delay, cancelled: false }
      timers.push(timer)
      return () => {
        timer.cancelled = true
      }
    }
  })
  return { animation, frames, timers, shown, finished: () => done }
}

/** Hands the frame that the spring asked for each of these times, and stops when it asked for none. */
function play(run: Run, times: readonly number[]): number {
  let delivered = 0
  for (const time of times) {
    const frame = run.frames.find((candidate) => !candidate.ran && !candidate.cancelled)
    if (!frame) break
    frame.call(time)
    delivered += 1
  }
  return delivered
}

describe('a spring on its own clock', () => {
  it('settles on the frame that carries the time that passed, 400 px from rest in 400 ms', () => {
    const run = start({ from: 0, velocity: 0, to: 400 })
    play(run, [0, 400])
    expect(run.finished()).toBe(1)
    expect(run.animation.value).toBe(400)
    expect(run.shown.at(-1)).toEqual({ value: 400, velocity: 0 })
  })

  it('is in the same place at the same time at 60, 10 and 2 frames a second', () => {
    const slow: Spring = { damping: 1, response: 1 }
    const sampled = [500, 1_000]
    for (const rate of [60, 10, 2]) {
      const run = start({ from: 0, velocity: 0, to: 400, spring: slow })
      const seen = new Map<number, number>()
      for (let index = 0; index <= rate; index += 1) {
        const time = (index * 1_000) / rate
        if (play(run, [time]) === 0) break
        if (sampled.includes(time)) seen.set(time, run.shown.at(-1)?.value ?? Number.NaN)
      }
      expect(seen.size, `samples at ${rate} frames a second`).toBe(sampled.length)
      for (const time of sampled) {
        const expected = stepSpring({ value: 0, velocity: 0 }, 400, slow, time / 1_000).value
        expect(seen.get(time), `at ${time} ms and ${rate} frames a second`).toBeCloseTo(expected, 6)
      }
    }
  })

  it('ends in two frames at two frames a second, the first at time 0 and the second at 500 ms', () => {
    const run = start({ from: 0, velocity: 0, to: 400 })
    let delivered = 0
    for (let index = 0; index < 12 && run.finished() === 0; index += 1) {
      delivered += play(run, [index * 500])
    }
    expect(run.finished()).toBe(1)
    expect(delivered).toBe(2)
    expect(run.timers).toHaveLength(1)
    expect(run.timers[0]?.cancelled).toBe(true)
  })

  it('ends in one frame at the target, however long the gap since the last frame', () => {
    for (const gap of [400, 1_000, 30_000, 3_600_000]) {
      const run = start({ from: 0, velocity: 0, to: 400 })
      expect(play(run, [0, gap])).toBe(2)
      expect(run.finished(), `after a gap of ${gap} ms`).toBe(1)
      expect(run.shown.at(-1), `after a gap of ${gap} ms`).toEqual({ value: 400, velocity: 0 })
      for (const frame of run.shown) {
        expect(Number.isFinite(frame.value) && Number.isFinite(frame.velocity)).toBe(true)
      }
    }
  })

  it('gives the spring’s own velocity with each frame, and zero on the frame that settles', () => {
    const run = start({ from: 0, velocity: 0, to: 400 })
    play(run, [0, 100])
    const expected = stepSpring({ value: 0, velocity: 0 }, 400, SHEET_SPRING, 0.1)
    const second = run.shown[1]
    expect(typeof second?.velocity).toBe('number')
    expect(second?.value).toBeCloseTo(expected.value, 6)
    expect(second?.velocity).toBeCloseTo(expected.velocity, 6)
    expect(expected.velocity).toBeGreaterThan(1_000)
    play(run, [400])
    expect(run.finished()).toBe(1)
    expect(run.shown.at(-1)).toEqual({ value: 400, velocity: 0 })
  })
})

describe('a spring’s time limit', () => {
  it('ends the spring at its target once when the limit passes and no frame came', () => {
    const run = start({ from: 0, velocity: 0, to: 400 })
    expect(run.timers).toHaveLength(1)
    expect(run.timers[0]?.delay).toBe(1_040)
    run.timers[0]?.run()
    expect(run.shown).toEqual([{ value: 400, velocity: 0 }])
    expect(run.finished()).toBe(1)
    expect(run.frames).toHaveLength(1)
    expect(run.frames[0]?.cancelled).toBe(true)
    expect(run.animation.value).toBe(400)
  })

  it('ends a spring that is part way at its target when the limit passes', () => {
    const run = start({ from: 0, velocity: 0, to: 400 })
    play(run, [0, 100])
    expect(run.shown).toHaveLength(2)
    expect(run.timers).toHaveLength(1)
    run.timers[0]?.run()
    expect(run.shown).toHaveLength(3)
    expect(run.shown.at(-1)).toEqual({ value: 400, velocity: 0 })
    expect(run.finished()).toBe(1)
  })
})

describe('a spring that has ended', () => {
  it('calls nothing when its timer or its frame is called after it was stopped', () => {
    const run = start({ from: 0, velocity: 0, to: 400 })
    expect(run.timers).toHaveLength(1)
    play(run, [0])
    expect(run.shown).toHaveLength(1)
    run.animation.stop()
    expect(run.timers[0]?.cancelled).toBe(true)
    expect(run.frames.at(-1)?.cancelled).toBe(true)
    run.timers[0]?.run()
    run.frames.at(-1)?.call(500)
    expect(run.shown).toHaveLength(1)
    expect(run.finished()).toBe(0)
  })

  it('calls nothing when its timer or its frame is called after it settled', () => {
    const run = start({ from: 0, velocity: 0, to: 400 })
    expect(run.timers).toHaveLength(1)
    play(run, [0, 400])
    expect(run.finished()).toBe(1)
    expect(run.shown).toHaveLength(2)
    expect(run.timers[0]?.cancelled).toBe(true)
    run.timers[0]?.run()
    run.frames.at(-1)?.call(900)
    expect(run.shown).toHaveLength(2)
    expect(run.finished()).toBe(1)
  })

  it('calls nothing when its frame or its timer is called after the limit ended it', () => {
    const run = start({ from: 0, velocity: 0, to: 400 })
    expect(run.timers).toHaveLength(1)
    run.timers[0]?.run()
    expect(run.finished()).toBe(1)
    expect(run.shown).toHaveLength(1)
    run.frames[0]?.call(100)
    run.timers[0]?.run()
    expect(run.shown).toHaveLength(1)
    expect(run.finished()).toBe(1)
    expect(run.animation.value).toBe(400)
  })
})

describe('the spring’s closed form', () => {
  it('takes one long step to the place that steps of 64 ms reach, from a start that moves', () => {
    for (const velocity of [300, -2_000]) {
      const from = { value: 0, velocity }
      const whole = stepSpring(from, 400, SHEET_SPRING, 0.4)
      let parts = from
      for (let step = 0; step < 6; step += 1) {
        parts = stepSpring(parts, 400, SHEET_SPRING, 0.064)
      }
      parts = stepSpring(parts, 400, SHEET_SPRING, 0.016)
      expect(parts.value, `from a velocity of ${velocity}`).toBeCloseTo(whole.value, 8)
      expect(parts.velocity, `from a velocity of ${velocity}`).toBeCloseTo(whole.velocity, 8)
    }
  })
})
