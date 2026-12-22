function bench(n) {
  let acc = 1.0;
  for (let i = 0; i < n; i++) {
    acc = acc * 0.9999995 + ((i & 255) + 1) * 0.125;
  }
  return Math.floor(acc * 1000);
}
