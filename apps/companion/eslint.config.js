import js from '@eslint/js'
import tseslint from 'typescript-eslint'
import reactHooks from 'eslint-plugin-react-hooks'

// The WebView is the least trusted surface in the product. A renderer that wrote markup would be the
// one way a package could put an element on the page, so nothing may.
const noMarkup = [
  {
    selector: 'JSXAttribute[name.name="dangerouslySetInnerHTML"]',
    message: 'Nothing in this application turns a string into markup.'
  },
  {
    selector: 'MemberExpression[property.name="innerHTML"]',
    message: 'Nothing in this application turns a string into markup.'
  },
  {
    selector: 'MemberExpression[property.name="outerHTML"]',
    message: 'Nothing in this application turns a string into markup.'
  },
  {
    selector: 'NewExpression[callee.name="Function"]',
    message: 'The bundle evaluates no code it was not built with.'
  },
  {
    selector: 'CallExpression[callee.name="eval"]',
    message: 'The bundle evaluates no code it was not built with.'
  }
]

// The phone's Back is one stack of open surfaces that the host port's Back event closes from the top.
// A surface that held a history entry, or a listener of the browser's own moves, would be a second
// owner of the Back, so none of the interface's sources may.
//
// These rules are a FENCE against the ordinary forms. The forms that this check does not inspect are
// listed once, in `test/back-history-source.test.ts`, which also reads the sources by the same forms.
// The plants in `test/lint-plants/back-owner.ts` hold one form for each branch of a selector: each
// stands under a disable comment, and an unused disable comment is an error, so a selector that stops
// reading its form fails the lint.
const HISTORY_CALLS = '/^(pushState|replaceState|go|back|forward)$/'
const BROWSER_MOVES = '/^(popstate|hashchange)$/'
const MOVE_HANDLERS = '/^on(popstate|hashchange)$/'
const LISTENER_CALLS = '/^(addEventListener|removeEventListener)$/'

// A name in a syntax tree is an identifier after a dot or a literal in a bracket; both are read.
const named = (path, pattern) => `:matches([${path}.name=${pattern}], [${path}.value=${pattern}])`
// The thing a call or a write is made on: the global of that name, or a member of any object by it.
const heldBy = (path, thing) =>
  `:matches([${path}.name="${thing}"], [${path}.property.name="${thing}"], [${path}.property.value="${thing}"])`

const NO_ENTRY = 'No surface holds a history entry: the phone closes a surface from its stack of open surfaces.'
const NO_MOVES = 'Nothing listens for the browser moving through its history: the Back arrives as a host port event.'
const noHistory = [
  { selector: `CallExpression${named('callee.property', HISTORY_CALLS)}${heldBy('callee.object', 'history')}`, message: NO_ENTRY },
  { selector: `AssignmentExpression${named('left.property', '"hash"')}${heldBy('left.object', 'location')}`, message: NO_ENTRY },
  { selector: `CallExpression${named('callee.property', '"assign"')}${heldBy('callee.object', 'location')}`, message: NO_ENTRY },
  { selector: `CallExpression${heldBy('callee.object', 'navigation')}`, message: NO_ENTRY },
  {
    selector:
      `CallExpression:matches([callee.name=${LISTENER_CALLS}], [callee.property.name=${LISTENER_CALLS}], ` +
      `[callee.property.value=${LISTENER_CALLS}]):matches([arguments.0.value=${BROWSER_MOVES}], ` +
      `[arguments.0.quasis.0.value.cooked=${BROWSER_MOVES}])`,
    message: NO_MOVES
  },
  {
    selector:
      `AssignmentExpression:matches([left.name=${MOVE_HANDLERS}], [left.property.name=${MOVE_HANDLERS}], ` +
      `[left.property.value=${MOVE_HANDLERS}])`,
    message: NO_MOVES
  }
]

// Only the host port can receive Android Back.
const noBackEventRequest = [
  { selector: 'Identifier[name="krBackState"]', message: 'Only the host port owns Android Back.' },
  { selector: 'Literal[value="krBackState"]', message: 'Only the host port owns Android Back.' },
  { selector: 'TemplateElement[value.cooked="krBackState"]', message: 'Only the host port owns Android Back.' },
  { selector: 'Identifier[name="onBackButtonPress"]', message: 'Use the native Back channel in the host port.' },
  { selector: 'Literal[value="onBackButtonPress"]', message: 'Use the native Back channel in the host port.' },
  { selector: 'TemplateElement[value.cooked="onBackButtonPress"]', message: 'Use the native Back channel in the host port.' },
  {
    selector:
      'CallExpression:matches([callee.name="addPluginListener"], [callee.property.name="addPluginListener"], ' +
      '[callee.property.value="addPluginListener"]):matches([arguments.0.value="back-button"], ' +
      '[arguments.1.value="back-button"], [arguments.1.quasis.0.value.cooked="back-button"])',
    message: 'Use the native Back channel in the host port.'
  }
]

// One caller subscribes to the host port's Back: the stack of open surfaces. The port's member has a
// name of its own, so that a component's `onBack` prop can be called without meeting this rule.
const noBackSubscription = [
  {
    selector: `CallExpression${named('callee.property', '"onPlatformBack"')}`,
    message: 'Only src/components/back-stack.tsx subscribes to the host port’s Back: every surface joins its stack.'
  }
]

export default tseslint.config(
  {
    ignores: [
      'dist',
      'dist-harness',
      'src-tauri',
      'playwright-report',
      'test-results',
      // What the native builds write beside their sources: the platform plugin's copy of Tauri's
      // own packages, and Gradle's and Swift's outputs with their reports.
      'native/**/.tauri',
      'native/**/build',
      'native/**/.build',
      // The linter's own configuration is not linted.
      'eslint.config.js'
    ]
  },
  js.configs.recommended,
  tseslint.configs.recommendedTypeChecked,
  {
    languageOptions: {
      parserOptions: {
        // Both projects: the application's own files, and the build configuration beside them.
        project: ['./tsconfig.json', './tsconfig.node.json'],
        tsconfigRootDir: import.meta.dirname
      }
    }
  },
  {
    plugins: { 'react-hooks': reactHooks },
    rules: {
      ...reactHooks.configs.recommended.rules,
      'no-restricted-properties': [
        'error',
        {
          object: 'document',
          property: 'write',
          message: 'The interface builds elements; it never writes markup.'
        }
      ],
      'no-restricted-syntax': ['error', ...noMarkup]
    }
  },
  {
    // The interface's sources: no history entry and no listener of the browser's moves, one module for
    // the native Back channel and one caller of the host port's Back. A test may move the browser to
    // set a case up.
    files: ['src/**/*.ts', 'src/**/*.tsx'],
    rules: {
      'no-restricted-syntax': ['error', ...noMarkup, ...noHistory, ...noBackEventRequest, ...noBackSubscription]
    }
  },
  {
    files: ['src/host/tauri.ts'],
    rules: {
      'no-restricted-syntax': ['error', ...noMarkup, ...noHistory, ...noBackSubscription]
    }
  },
  {
    files: ['src/components/back-stack.tsx'],
    rules: {
      'no-restricted-syntax': ['error', ...noMarkup, ...noHistory, ...noBackEventRequest]
    }
  },
  {
    // The plants of the rules above: each refused form, under a disable comment. A comment that
    // disables nothing is an error, so a rule that stops reading its form fails the lint.
    files: ['test/lint-plants/*.ts'],
    linterOptions: { reportUnusedDisableDirectives: 'error' },
    rules: {
      'no-restricted-syntax': ['error', ...noMarkup, ...noHistory, ...noBackEventRequest, ...noBackSubscription]
    }
  },
  {
    files: ['scripts/**/*.mjs'],
    ...tseslint.configs.disableTypeChecked,
    languageOptions: {
      globals: { process: 'readonly', console: 'readonly' }
    }
  },
  {
    // A test drives the interface the way a person does, including handing it the failure shape a
    // command actually rejects with, which is data rather than an Error.
    files: ['test/**/*.ts', 'test/**/*.tsx'],
    rules: {
      '@typescript-eslint/prefer-promise-reject-errors': 'off',
      '@typescript-eslint/require-await': 'off'
    }
  }
)
