'use strict';
// Starts a headed Chromium and then a headed Firefox, each with a profile folder of its own and the
// page next to this script, from the session's shell. The leg's own shell reads the processes and
// takes the pictures from outside, and signals this script through files in the run folder:
//   ready-<name>   written when the page has loaded (holds the title and the executable)
//   shot-<name>    written by the leg when it has finished with that browser
//   closed-<name>  written after the browser's context is closed
// This script ends each browser only through Playwright's own close. It never signals a process.
// It is a .cjs file because it uses require and the repository's package.json makes .js files modules.
const fs = require('fs');
const path = require('path');

const run = process.argv[2];
const playwright = require(require.resolve('playwright', { paths: [process.env.DP_PW] }));
const mark = (name, text) => fs.writeFileSync(path.join(run, name), text || '');
const exists = (name) => fs.existsSync(path.join(run, name));
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const page = 'file://' + path.join(run, 'page', 'index.html');

async function waitFor(name, ms) {
  const end = Date.now() + ms;
  while (!exists(name)) {
    if (Date.now() > end) return false;
    await sleep(500);
  }
  return true;
}

const chromiumArguments = [
  '--use-mock-keychain', '--password-store=basic', '--no-first-run',
  '--no-default-browser-check', '--disable-background-networking', '--disable-component-update',
];
const firefoxPreferences = {
  'toolkit.telemetry.enabled': false,
  'toolkit.telemetry.unified': false,
  'datareporting.healthreport.uploadEnabled': false,
  'datareporting.policy.dataSubmissionEnabled': false,
  'app.shield.optoutstudies.enabled': false,
  'app.normandy.enabled': false,
  'network.captive-portal-service.enabled': false,
  'app.update.enabled': false,
  'app.update.auto': false,
  'browser.shell.checkDefaultBrowser': false,
};

async function one(name, type, options) {
  const profile = path.join(run, 'profiles', name);
  fs.mkdirSync(profile, { recursive: true });
  let context;
  try {
    context = await type.launchPersistentContext(profile, Object.assign({ headless: false }, options));
    const tab = context.pages()[0] || (await context.newPage());
    await tab.goto(page);
    mark('ready-' + name, JSON.stringify({ title: await tab.title(), executable: type.executablePath() }));
  } catch (error) {
    mark('failed-' + name, String(error));
    if (context) await context.close().catch(() => {});
    return false;
  }
  const finished = await waitFor('shot-' + name, 600000);
  await context.close();
  mark('closed-' + name, finished ? 'yes' : 'timeout');
  return finished;
}

(async () => {
  const chromiumOk = await one('chromium', playwright.chromium, { args: chromiumArguments });
  const firefoxOk = await one('firefox', playwright.firefox, { firefoxUserPrefs: firefoxPreferences });
  // Camoufox is a named limit: nothing downloads it. If the runner happens to hold the binary, it
  // gets one launch.
  const binary = process.env.DP_CAMOUFOX;
  if (binary && fs.existsSync(binary)) {
    try {
      const browser = await playwright.firefox.launch({ executablePath: binary, headless: false });
      await browser.close();
      mark('camoufox.txt', 'launched once and closed');
    } catch (error) {
      mark('camoufox.txt', 'LIMIT: the launch failed: ' + String(error).split('\n')[0]);
    }
  } else {
    mark('camoufox.txt', 'LIMIT: no Camoufox binary on this runner, and the leg installs none');
  }
  process.exit(chromiumOk && firefoxOk ? 0 : 1);
})().catch((error) => {
  mark('failed-script', String(error));
  process.exit(2);
});
