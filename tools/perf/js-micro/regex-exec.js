function bench(n) {
  const parts = new Array(n);
  for (let i = 0; i < n; i++) {
    parts[i] = "item123 ";
  }
  const text = parts.join("");
  const re = /item(\d+)/g;
  let acc = 0;
  let match;
  while ((match = re.exec(text)) !== null) {
    acc += match[1].length;
  }
  return acc;
}
