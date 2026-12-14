// Fixture: the second external `defer` script of a page. It must run after
// `script-defer-a.js` because external deferred scripts execute in document
// order after parsing.
window.deferOrder.push('b');
