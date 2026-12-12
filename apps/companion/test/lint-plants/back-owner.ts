/**
 * The forms that the lint rules of the phone's Back refuse, planted under a disable comment: one form
 * for each branch of a selector.
 *
 * The rules (`eslint.config.js`: no history entry, no listener of the browser's moves, one module for
 * the native Back channel, one caller of the host port's Back) read syntax, so these are the forms
 * that they read. The lint treats a disable comment that disables nothing as an error: a rule that stops
 * reading one of these forms fails the lint here. The forms that this check does not inspect are listed
 * once, in `test/back-history-source.test.ts`.
 *
 * Nothing runs this file and nothing imports it.
 */

declare const navigation: { navigate(url: string): unknown; back(): unknown }
declare const windowLike: { readonly navigation: typeof navigation }
// eslint-disable-next-line no-restricted-syntax -- the declaration names the refused identifier itself
declare const app: { onBackButtonPress(callback: () => void): Promise<unknown> }
declare const plugins: {
  addPluginListener(plugin: string, event: string, callback: () => void): Promise<unknown>
}
declare const port: { onPlatformBack(listener: () => void): () => void }
declare const handler: () => void
// eslint-disable-next-line no-restricted-syntax -- the declaration names the refused identifier itself
declare function onBackButtonPress(callback: () => void): Promise<unknown>
declare function addPluginListener(plugin: string, event: string, callback: () => void): Promise<unknown>

export function plants(): void {
  // eslint-disable-next-line no-restricted-syntax -- a history call
  history.pushState({}, '')
  // eslint-disable-next-line no-restricted-syntax -- a history call on the window's history
  window.history.replaceState(null, '')
  // eslint-disable-next-line no-restricted-syntax -- a history call with a bracket and a literal name
  history['go'](-1)
  // eslint-disable-next-line no-restricted-syntax -- brackets with literal names all the way
  window['history']['back']()
  // eslint-disable-next-line no-restricted-syntax -- a write of the location's hash
  location.hash = '#open'
  // eslint-disable-next-line no-restricted-syntax -- a write of the location's hash by bracket
  window.location['hash'] = '#open'
  // eslint-disable-next-line no-restricted-syntax -- a write of the hash of the window's location by a bracket
  window['location'].hash = '#open'
  // eslint-disable-next-line no-restricted-syntax -- the location's assign call
  location.assign('#open')
  // eslint-disable-next-line no-restricted-syntax -- the location's assign call with the callee's name by a bracket
  location['assign']('#open')
  // eslint-disable-next-line no-restricted-syntax -- the assign call on the window's location
  window.location.assign('#open')
  // eslint-disable-next-line no-restricted-syntax -- the assign call on the window's location by a bracket
  window['location'].assign('#open')
  // eslint-disable-next-line no-restricted-syntax -- a call of the navigation interface
  navigation.navigate('#open')
  // eslint-disable-next-line no-restricted-syntax -- another call of the navigation interface
  windowLike.navigation.back()
  // eslint-disable-next-line no-restricted-syntax -- the navigation's navigate call by a bracket of the window
  windowLike['navigation'].navigate('#open')
  // eslint-disable-next-line no-restricted-syntax -- a listener of the browser's moves
  window.addEventListener('popstate', handler)
  // eslint-disable-next-line no-restricted-syntax -- the bare global listener call
  addEventListener('popstate', handler)
  // eslint-disable-next-line no-restricted-syntax -- a template literal as the event's name
  window.addEventListener(`hashchange`, handler)
  // eslint-disable-next-line no-restricted-syntax -- a bracket call of the listener's removal
  window['removeEventListener']('popstate', handler)
  // eslint-disable-next-line no-restricted-syntax -- a handler property
  window.onpopstate = handler
  // eslint-disable-next-line no-restricted-syntax -- the handler property by a compound assignment
  window.onhashchange ??= handler
  // eslint-disable-next-line no-restricted-syntax -- the hash handler by a bracket assignment
  window['onhashchange'] = handler
  // eslint-disable-next-line no-restricted-syntax -- the bare global handler
  onpopstate = handler
  // eslint-disable-next-line no-restricted-syntax -- the native channel identifier
  void ({ krBackState: 1 })
  // eslint-disable-next-line no-restricted-syntax -- the native channel name
  void 'krBackState'
  // eslint-disable-next-line no-restricted-syntax -- the native channel template
  void `krBackState`
  // eslint-disable-next-line no-restricted-syntax -- the request for the framework's Back event
  void onBackButtonPress(handler)
  // eslint-disable-next-line no-restricted-syntax -- the request by a bracket with a literal name
  void app['onBackButtonPress'](handler)
  // eslint-disable-next-line no-restricted-syntax -- the Back event's name in a template
  void `onBackButtonPress`
  // eslint-disable-next-line no-restricted-syntax -- the plugin listener call with the Back event's name
  void addPluginListener('app', 'back-button', handler)
  // eslint-disable-next-line no-restricted-syntax -- the plugin listener call as a member
  void plugins.addPluginListener('app', 'back-button', handler)
  // eslint-disable-next-line no-restricted-syntax -- the plugin listener call as a member by a bracket
  void plugins['addPluginListener']('app', 'back-button', handler)
  // eslint-disable-next-line no-restricted-syntax -- the plugin listener call with a template as the name
  void addPluginListener('app', `back-button`, handler)
  // eslint-disable-next-line no-restricted-syntax -- the plugin listener call with the name first
  void addPluginListener('back-button', 'app', handler)
  // eslint-disable-next-line no-restricted-syntax -- a second caller of the host port's Back
  port.onPlatformBack(handler)
  // eslint-disable-next-line no-restricted-syntax -- a second caller of the host port's Back by a bracket
  port['onPlatformBack'](handler)
}
