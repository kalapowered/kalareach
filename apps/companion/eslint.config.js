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
const HISTORY_CALLS = '/^(pushState|replaceState|go|back|forward)$/'
const noHistory = [
  {
    selector: `CallExpression[callee.object.name="history"][callee.property.name=${HISTORY_CALLS}]`,
    message: 'No surface holds a history entry: the phone closes a surface from its stack of open surfaces.'
  },
  {
    selector: `CallExpression[callee.object.property.name="history"][callee.property.name=${HISTORY_CALLS}]`,
    message: 'No surface holds a history entry: the phone closes a surface from its stack of open surfaces.'
  },
  {
    selector:
      'CallExpression[callee.property.name=/^(addEventListener|removeEventListener)$/][arguments.0.value=/^(popstate|hashchange)$/]',
    message: 'Nothing listens for the browser moving through its history: the Back arrives as a host port event.'
  },
  {
    selector: 'AssignmentExpression[left.property.name=/^on(popstate|hashchange)$/]',
    message: 'Nothing listens for the browser moving through its history: the Back arrives as a host port event.'
  }
]

// One file asks the framework for the Back event, once for each page load.
const noBackEventRequest = [
  {
    selector: 'Identifier[name="onBackButtonPress"]',
    message: 'Only src/host/back-event.ts asks the framework for the Back event.'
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
    // The interface's sources: no history entry and no listener of the browser's moves, and one file
    // for the framework's Back event. A test may move the browser to set a case up.
    files: ['src/**/*.ts', 'src/**/*.tsx'],
    rules: {
      'no-restricted-syntax': ['error', ...noMarkup, ...noHistory, ...noBackEventRequest]
    }
  },
  {
    files: ['src/host/back-event.ts'],
    rules: {
      'no-restricted-syntax': ['error', ...noMarkup, ...noHistory]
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
