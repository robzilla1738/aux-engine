function bench(n) {
  const map = new Map();
  for (let i = 0; i < n; i++) {
    map.set(i, i + 1);
  }
  let acc = 0;
  for (let i = 0; i < n; i++) {
    acc = (acc + map.get(i)) | 0;
  }
  for (const entry of map) {
    acc = (acc ^ entry[1]) | 0;
  }
  return acc;
}
