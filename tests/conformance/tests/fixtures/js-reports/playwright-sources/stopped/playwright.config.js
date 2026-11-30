// A run that stops at its first failure while a test of another worker is still running.
module.exports = {
  testDir: './e2e',
  fullyParallel: true,
  maxFailures: 1,
  workers: 2
}
