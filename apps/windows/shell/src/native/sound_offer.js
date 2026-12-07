(() => {
  if (window !== window.top || location.protocol !== 'https:') return 0;
  let mask = 0;
  for (const [kind, bit] of [['done', 1], ['waiting', 2], ['chat', 4], ['review', 8]]) {
    const offer = new CustomEvent('narrafork:connector-sound-owner-v1', {
      cancelable: true, detail: kind,
    });
    if (!window.dispatchEvent(offer)) mask |= bit;
  }
  return mask;
})()
