function bench(n) {
  const arr = [];
  for (let i = 0; i < n; i++) {
    arr.push(i & 255);
  }
  return arr
    .map((x) => x + 1)
    .filter((x) => (x & 1) === 0)
    .reduce((a, b) => a + b, 0);
}
