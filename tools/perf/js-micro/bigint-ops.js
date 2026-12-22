function bench(n) {
  const mask = 0xffffffffffffffffn;
  let acc = 1n;
  for (let i = 0; i < n; i++) {
    const step = BigInt(i + 1);
    acc = ((acc + step) * 3n ^ step) & mask;
  }
  return Number(acc & 0xffffffffn);
}
