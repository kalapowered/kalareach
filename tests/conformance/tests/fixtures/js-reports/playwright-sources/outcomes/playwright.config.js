// Two projects that run every file, two retries, one worker, and no browser: no test asks for a page.
module.exports = {
  testDir: './e2e',
  retries: 2,
  workers: 1,
  projects: [{ name: 'one' }, { name: 'two' }]
}
