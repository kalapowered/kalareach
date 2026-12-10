/**
 * What the Markdown renderer will and will not put on the page.
 *
 * The interesting cases are all the same shape: a package or an agent prints something, and the
 * question is whether the interface turns it into a thing the person can be tricked into
 * activating.
 */

import { describe, expect, it, vi } from 'vitest'
import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { openableScheme, renderMarkdown } from '../src/markdown/render'

function show(source: string, overrides: Partial<Parameters<typeof renderMarkdown>[1]> = {}) {
  const context = {
    openLink: vi.fn(),
    importImage: vi.fn(),
    importedImages: new Map<string, string>(),
    ...overrides
  }
  const view = render(<div data-testid="out">{renderMarkdown(source, context)}</div>)
  return { context, view }
}

describe('the Markdown renderer', () => {
  it('renders the ordinary things as elements', () => {
    show('# Heading\n\nSome **bold** and `code`.\n\n- one\n- two\n')
    expect(screen.getByRole('heading', { name: 'Heading' })).toBeInTheDocument()
    expect(screen.getByText('bold').tagName).toBe('STRONG')
    expect(screen.getByText('code').tagName).toBe('CODE')
    expect(screen.getAllByRole('listitem')).toHaveLength(2)
  })

  // KR-REQ-13.21: Markdown renders through an allowlist, and raw HTML never becomes markup.
  it('never turns raw HTML into markup', () => {
    show('<img src=x onerror="alert(1)">\n\nAfter.')
    expect(screen.queryByRole('img')).toBeNull()
    expect(screen.getByTestId('out').querySelector('img')).toBeNull()
    expect(screen.getByTestId('out').textContent).toContain('<img')
  })

  it('never turns an inline script tag into markup either', () => {
    show('Before <script>window.stolen = 1</script> after.')
    expect(screen.getByTestId('out').querySelector('script')).toBeNull()
    expect(screen.getByTestId('out').textContent).toContain('<script>')
  })

  // KR-REQ-13.22: a link in a conversation that lists pictures opens only when the person clicks it.
  it('renders an https link as a control that asks the backend to open it', async () => {
    const { context } = show('[the guide](https://docs.example.org/guide)')
    const link = screen.getByRole('button', { name: 'the guide' })
    expect(link.tagName).toBe('BUTTON')
    expect(context.openLink).not.toHaveBeenCalled()
    await userEvent.click(link)
    expect(context.openLink).toHaveBeenCalledWith('https://docs.example.org/guide')
  })

  // KR-REQ-13.21: a script URL is never something the person can activate.
  it('does not make a script URL activatable at all', () => {
    show('[press me](javascript:alert(1))')
    expect(screen.queryByRole('button')).toBeNull()
    expect(screen.getByTestId('out').querySelector('a')).toBeNull()
    expect(screen.getByTestId('out').textContent).toContain('press me')
  })

  it('does not make a file URL activatable either', () => {
    show('[open it](file:///etc/passwd)')
    expect(screen.queryByRole('button')).toBeNull()
    expect(screen.getByTestId('out').textContent).toContain('file:///etc/passwd')
  })

  // KR-REQ-13.21: no anchor is rendered, so no printed link can navigate the application away.
  it('never emits an anchor element, so the page cannot navigate', () => {
    show('[a](https://example.org) and [b](https://example.org/b)')
    expect(screen.getByTestId('out').querySelectorAll('a')).toHaveLength(0)
  })

  // KR-REQ-13.22 and KR-REQ-13.23: an image an agent printed is not fetched automatically.
  it('does not fetch an image because an agent printed a URL', () => {
    const { context } = show('![a screenshot](https://example.org/a.png)')
    expect(screen.getByTestId('out').querySelector('img')).toBeNull()
    expect(context.importImage).not.toHaveBeenCalled()
    expect(screen.getByRole('button', { name: 'Load this image' })).toBeInTheDocument()
  })

  // KR-REQ-13.23: an image is fetched only by the person's explicit import of that image.
  it('imports an image only when the person asks for that image', async () => {
    const { context } = show('![a screenshot](https://example.org/a.png)')
    await userEvent.click(screen.getByRole('button', { name: 'Load this image' }))
    expect(context.importImage).toHaveBeenCalledWith('https://example.org/a.png')
  })

  it('says why an import was refused on one line under the control that asked', () => {
    show('![a screenshot](https://example.org/a.png)', {
      importFailures: new Map([['https://example.org/a.png', 'The host refused that address.']])
    })
    const placeholder = screen.getByTestId('out').querySelector('.md-image-placeholder')
    expect(within(placeholder as HTMLElement).getAllByRole('alert')).toHaveLength(1)
    expect(within(placeholder as HTMLElement).getByRole('alert')).toHaveTextContent('The host refused that address.')
    expect(within(placeholder as HTMLElement).getByRole('button', { name: 'Load this image' })).toBeInTheDocument()
  })

  it('shows no failure line for an image that nothing refused', () => {
    show('![a screenshot](https://example.org/a.png)', {
      importFailures: new Map([['https://example.org/b.png', 'Another image was refused.']])
    })
    expect(screen.queryByRole('alert')).toBeNull()
  })

  it('shows an image once it has been imported', () => {
    show('![a screenshot](https://example.org/a.png)', {
      importedImages: new Map([['https://example.org/a.png', 'blob:imported']])
    })
    const image = screen.getByRole('img', { name: 'a screenshot' })
    expect(image).toHaveAttribute('src', 'blob:imported')
  })

  // A press on an image's control must never reach a link's handler: no control stands inside another.
  it('draws the control of an image in a link beside the link, so pressing it never opens the link', async () => {
    const { context } = show('[![x](https://a.test/x.png)](https://b.test/)')
    const out = screen.getByTestId('out')
    expect(out.querySelectorAll('button button')).toHaveLength(0)
    expect(out.querySelectorAll('button.md-link .md-image-placeholder')).toHaveLength(0)

    await userEvent.click(screen.getByRole('button', { name: 'Load this image' }))
    expect(context.importImage).toHaveBeenCalledWith('https://a.test/x.png')
    expect(context.openLink).toHaveBeenCalledTimes(0)

    // With no words left, the link shows its target.
    await userEvent.click(screen.getByRole('button', { name: 'https://b.test/' }))
    expect(context.openLink).toHaveBeenCalledTimes(1)
    expect(context.openLink).toHaveBeenCalledWith('https://b.test/')
  })

  it('draws the image first and keeps the words that remain in the link', async () => {
    const { context } = show('[**![x](https://a.test/x.png)** the chart](https://b.test/)')
    const out = screen.getByTestId('out')
    const placeholder = out.querySelector('.md-image-placeholder')
    const link = screen.getByRole('button', { name: 'the chart' })
    expect(out.querySelectorAll('button button')).toHaveLength(0)
    expect(link.querySelector('strong')).toBeNull()
    expect(placeholder?.compareDocumentPosition(link)).toBe(Node.DOCUMENT_POSITION_FOLLOWING)
    await userEvent.click(link)
    expect(context.openLink).toHaveBeenCalledTimes(1)
    expect(context.importImage).toHaveBeenCalledTimes(0)
  })

  it('draws an imported image in a link outside the link as well', async () => {
    const { context } = show('[![x](https://a.test/x.png)](https://b.test/)', {
      importedImages: new Map([['https://a.test/x.png', 'blob:imported']])
    })
    const out = screen.getByTestId('out')
    expect(out.querySelectorAll('button img')).toHaveLength(0)
    await userEvent.click(screen.getByRole('img', { name: 'x' }))
    expect(context.openLink).toHaveBeenCalledTimes(0)
  })

  it('shows an image that is not loaded by a shortened address and keeps the full target as its title', () => {
    const target = `https://example.org/${'a'.repeat(100)}.png`
    show(`![a screenshot](${target})`)
    const placeholder = screen.getByTestId('out').querySelector('.md-image-placeholder')
    expect(placeholder).toHaveAttribute('title', target)
    expect(placeholder?.textContent).toContain('Image not loaded: https://example.org/')
    expect(placeholder?.textContent).not.toContain(target)
  })

  // KR-REQ-13.23: an image whose scheme the application does not open offers no import at all.
  it('offers no import for an image whose scheme is not one the application opens', () => {
    show('![x](data:image/png;base64,AAAA)')
    expect(screen.queryByRole('button', { name: 'Load this image' })).toBeNull()
  })

  it('bounds a very long source rather than rendering all of it', () => {
    show(`${'word '.repeat(80_000)}`)
    expect(screen.getByTestId('out').textContent.length).toBeLessThan(220_000)
  })

  it('agrees with the backend about which schemes are openable', () => {
    expect(openableScheme('https://example.org')).toBe(true)
    expect(openableScheme('mailto:a@example.org')).toBe(true)
    expect(openableScheme('http://example.org')).toBe(false)
    expect(openableScheme('JAVASCRIPT:alert(1)')).toBe(false)
    expect(openableScheme('kalareach-internal://run')).toBe(false)
  })
})
