// Tests that run past the time they are given, with two retries.
module.exports = {
  testDir: './e2e',
  retries: 2,
  timeout: 500,
  workers: 1
}
