# Pinned Production Framework Test Fixtures (MIT)

These minified browser bundles are unmodified/bundled real npm production releases used by `crates/ae-runtime/tests/production_frameworks.rs` to test Aux Engine DOM, Event, Fetch, History, Hydration, Error Boundary, Form, Unmount, and JS VM conformance:

- `react.prod.min.js`: `react@19.3.1` + `react-dom@19.3.1` (`react-dom/client` `createRoot` & `hydrateRoot`, `scheduler`, production `NODE_ENV="production"` bundle via `esbuild@0.25.2`, MIT License)
- `nextjs_client.prod.min.js`: `next@15.3.1` client router & head manager (`next/dist/esm/shared/lib/router/router`, `head-manager`, `link`, `head`, `RouterContext`, `HeadManagerContext`, `resolve-href`, `parse-path`, production `NODE_ENV="production"` bundle sharing `globalThis.React`/`ReactDOM`, MIT License)
- `vue.global.prod.js`: `vue@3.5.47` (`node_modules/vue/dist/vue.global.prod.js`, official shipped global production bundle, MIT License)
- `svelte_app.prod.js` & `svelte_ssr.html`: `svelte@5.28.2` real compiled client (`generate: 'client', dev: false`, exporting `mount`, `hydrate`, `unmount`, `flushSync`, `App` with `<svelte:boundary>`) and server SSR (`svelte/server` `render`) component bundle (MIT License)
