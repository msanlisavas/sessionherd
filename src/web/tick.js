// The tab title moves while nobody looks at the page. Browsers slow down the timers of such pages, not these.
setInterval(() => postMessage(0), 250);
