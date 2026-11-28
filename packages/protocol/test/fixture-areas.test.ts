/**
 * Holds the list of packed fixture areas to the repository's fixture folders.
 *
 * `scripts/fixture-areas.json` says which folders under `fixtures/` the package carries and, for
 * each folder it does not carry, why not. A folder that stands on neither side fails here, so a
 * new area of vectors is either released with the package or named as one that stays out, and is
 * never left out by being forgotten. The pack step takes its list from that file: the cases that
 * read `scripts/prepack.mjs` parse it as a program and hold the one declaration of the list and its
 * three uses, with the one statement of the copy loop held whole. They do not run the pack, so they
 * show nothing about what an archive holds. They read only the statements that name the list, not
 * the other statements or their order; they hold each use where it stands, not where its value goes
 * (the `git` call that takes the dirty-tree paths, the file that the provenance member is written
 * to); they compare names as text, not by what `readFileSync`, `join` or `packageDirectory` mean;
 * and they do not read the parse diagnostics, which a pack would show as a failure.
 */

import { readdirSync, readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import ts from 'typescript'
import { describe, expect, it } from 'vitest'

const repositoryRoot = join(dirname(fileURLToPath(import.meta.url)), '..', '..', '..')
const packageScripts = join(repositoryRoot, 'packages', 'protocol', 'scripts')
const packScript = join(packageScripts, 'prepack.mjs')

const LIST_STATEMENT =
  "JSON.parse(readFileSync(join(packageDirectory, 'scripts', 'fixture-areas.json'), 'utf8')).released"
const DIRTY_TREE_USE = '...FIXTURES.map((area) => `fixtures/${area}`)'
// The printer keeps the line breaks of the options object, so the copy statement is compared with
// its white space squeezed to single spaces.
const COPY_STATEMENT =
  "cpSync(join(repositoryRoot, 'fixtures', area), join(packageDirectory, 'fixtures', area), { recursive: true });"
const squeeze = (text: string): string => text.replace(/\s+/g, ' ')

/**
 * What is wrong with the way a pack script sets and uses `FIXTURES`, or an empty list when nothing
 * is. The name has to be declared once, as the `released` member of `fixture-areas.json` and
 * nothing else, and may appear only in the dirty-tree paths, in a copy loop whose one statement is
 * the `cpSync` of the area's folder with the option `recursive` and no other, and in the
 * provenance file: any other use (a `splice`, a `push`, an assignment) is a problem.
 */
function problemsWithPackList(source: string): string[] {
  const file = ts.createSourceFile('prepack.mjs', source, ts.ScriptTarget.Latest, true, ts.ScriptKind.JS)
  const printer = ts.createPrinter({ removeComments: true })
  const print = (node: ts.Node): string => printer.printNode(ts.EmitHint.Unspecified, node, file)
  const problems: string[] = []
  const sites: string[] = []

  const useOf = (name: ts.Identifier): { site: string; holds: boolean } => {
    const parent = name.parent
    const spread: ts.Node | undefined = parent.parent.parent
    if (ts.isVariableDeclaration(parent) && parent.name === name) {
      return { site: 'declaration', holds: parent.initializer !== undefined && print(parent.initializer) === LIST_STATEMENT }
    }
    if (ts.isPropertyAccessExpression(parent) && parent.name.text === 'map' && spread !== undefined && ts.isSpreadElement(spread)) {
      return { site: 'dirty-tree paths', holds: print(spread) === DIRTY_TREE_USE }
    }
    if (ts.isForOfStatement(parent) && parent.expression === name) {
      const body = ts.isBlock(parent.statement) ? parent.statement.statements : []
      return { site: 'copy loop', holds: body.length === 1 && squeeze(print(body[0])) === COPY_STATEMENT }
    }
    if (ts.isPropertyAssignment(parent) && parent.initializer === name && parent.name.getText(file) === 'fixtures') {
      return { site: 'provenance', holds: true }
    }
    return { site: 'other', holds: false }
  }

  const visit = (node: ts.Node): void => {
    if (ts.isIdentifier(node) && node.text === 'FIXTURES') {
      const { site, holds } = useOf(node)
      sites.push(site)
      if (!holds) problems.push(`FIXTURES at the ${site} is not as expected: ${print(node.parent)}`)
    }
    ts.forEachChild(node, visit)
  }
  visit(file)

  for (const site of ['declaration', 'dirty-tree paths', 'copy loop', 'provenance']) {
    const count = sites.filter((found) => found === site).length
    if (count !== 1) problems.push(`FIXTURES stands at the ${site} ${count} times`)
  }
  return problems
}

interface FixtureAreas {
  readonly released: string[]
  readonly not_released: Record<string, string>
}

const areas = JSON.parse(readFileSync(join(packageScripts, 'fixture-areas.json'), 'utf8')) as FixtureAreas

const folders = readdirSync(join(repositoryRoot, 'fixtures'), { withFileTypes: true })
  .filter((entry) => entry.isDirectory())
  .map((entry) => entry.name)
  .sort()

const notReleased = Object.keys(areas.not_released).sort()
const released = [...areas.released].sort()

describe('the fixture areas the protocol package carries', () => {
  it('has every folder under fixtures/ on the released list or on the list with a reason', () => {
    const unlisted = folders.filter((folder) => !released.includes(folder) && !notReleased.includes(folder))

    expect(
      unlisted,
      'these folders under fixtures/ are on neither list of packages/protocol/scripts/fixture-areas.json'
    ).toEqual([])
  })

  it('names no folder twice and no folder that does not exist', () => {
    const twice = released.filter((area, index) => released.indexOf(area) !== index)
    const both = released.filter((area) => notReleased.includes(area))
    const missing = [...released, ...notReleased].filter((area) => !folders.includes(area))

    expect({ twice, both, missing }).toEqual({ twice: [], both: [], missing: [] })
  })

  it('gives every folder it does not carry a reason', () => {
    const unexplained = notReleased.filter((area) => areas.not_released[area].trim() === '')

    expect(unexplained).toEqual([])
  })

  it('is the list the pack step reads for its dirty-tree check, its copy and its provenance', () => {
    expect(problemsWithPackList(readFileSync(packScript, 'utf8'))).toEqual([])
  })

  it('refuses a pack script that drops an area from the list or skips one in the copy', () => {
    const source = readFileSync(packScript, 'utf8')
    const change = (from: string, to: string): string => {
      expect(source, `the pack script no longer holds ${JSON.stringify(from)}`).toContain(from)
      return source.replace(from, to)
    }
    const filter = ".filter((area) => area !== 'relay')"
    const changed: Record<string, string> = {
      'a filter on the declaration line': change(').released\n', `).released${filter}\n`),
      'a filter on the next line': change(').released\n', `).released\n  ${filter}\n`),
      'a hand list with the statement kept in a comment': source.replace(
        /^const FIXTURES = JSON\.parse\([\s\S]*?\)\.released$/m,
        (statement) => `const FIXTURES = ['accounts']\n${statement.replace(/^/gm, '// ')}`
      ),
      'a splice after the declaration': change(').released\n', ').released\nFIXTURES.splice(0, 1)\n'),
      'a push after the declaration': change(').released\n', ").released\nFIXTURES.push('unlisted')\n"),
      'an assignment to a member': change(').released\n', ").released\nFIXTURES[0] = 'unlisted'\n"),
      'a splice on a line with a // in a string': change(').released\n', ").released\nconst link = 'https://example.org'; FIXTURES.splice(0, 1)\n"),
      'a dirty-tree check of one area': change(DIRTY_TREE_USE, "...FIXTURES.map(() => 'fixtures/relay')"),
      'a provenance list that omits an area': change('fixtures: FIXTURES\n', 'fixtures: FIXTURES.slice(1)\n'),
      'a skip in the copy loop': change(
        'for (const area of FIXTURES) {\n',
        "for (const area of FIXTURES) {\n  if (area === 'relay') continue\n"
      ),
      'a filter option in the copy': change(
        "join(packageDirectory, 'fixtures', area), {\n    recursive: true\n",
        "join(packageDirectory, 'fixtures', area), {\n    recursive: true,\n    filter: (path) => !path.endsWith('relay')\n"
      ),
      'a source path that replaces an area in the copy': change(
        "cpSync(join(repositoryRoot, 'fixtures', area),",
        "cpSync(join(repositoryRoot, 'fixtures', area === 'relay' ? 'cbor' : area),"
      ),
      'a removal of an area chained to the copy': change(
        'recursive: true\n  })\n}',
        "recursive: true\n  }), rmSync(join(packageDirectory, 'fixtures', 'relay'), { recursive: true, force: true })\n}"
      ),
      'a removal of an area after the copy in the loop': change(
        'recursive: true\n  })\n}',
        "recursive: true\n  })\n  rmSync(join(packageDirectory, 'fixtures', 'relay'), { recursive: true, force: true })\n}"
      ),
      'a provenance list that is another list': change('fixtures: FIXTURES\n', "fixtures: ['accounts']\n"),
      'a copy loop over another list': change('for (const area of FIXTURES) {\n', "for (const area of ['accounts']) {\n")
    }

    const accepted = Object.entries(changed)
      .filter(([, text]) => text === source || problemsWithPackList(text).length === 0)
      .map(([name]) => name)

    expect(accepted).toEqual([])
  })

  it('is the list the packages page states', () => {
    const page = readFileSync(join(repositoryRoot, 'docs', 'releases', 'packages.md'), 'utf8')
    const row = page.split('\n').find((line) => line.startsWith('| `kalareach-protocol-'))
    const stated = /under `fixtures\/` for the (.+?) areas/.exec(row ?? '')?.[1] ?? ''
    const named = [...stated.matchAll(/`([^`]+)`/g)].map((match) => match[1]).sort()

    expect(named).toEqual(released)
  })
})
