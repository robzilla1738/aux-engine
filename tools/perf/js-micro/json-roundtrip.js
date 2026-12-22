function bench(n) {
  const payload = {
    id: 42,
    name: "widget",
    active: true,
    tags: ["alpha", "beta", "gamma"],
    metrics: { count: 7, ratio: 0.75 },
  };
  let acc = 0;
  for (let i = 0; i < n; i++) {
    payload.id = i;
    const copy = JSON.parse(JSON.stringify(payload));
    acc += copy.metrics.count + copy.tags.length;
  }
  return acc;
}
