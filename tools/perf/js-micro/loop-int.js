function bench(n) {
  let acc = 0;
  for (let i = 0; i < n; i++) {
    acc = (acc + ((i * 3) ^ (i >>> 1))) | 0;
  }
  return acc;
}
