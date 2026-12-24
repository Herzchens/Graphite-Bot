-- An open chain ends only when no word fits, so in English it never does. Its used words were one
-- array, written back whole after every move: 540 KB for a chain of 50,000 words.
CREATE TABLE wordchain_words (
    channel_id BIGINT NOT NULL REFERENCES wordchain_chains(channel_id) ON DELETE CASCADE,
    -- What the previous word had to end with: the first letter, or the first syllable.
    link TEXT NOT NULL,
    word TEXT NOT NULL,
    PRIMARY KEY (channel_id, link, word)
);

INSERT INTO wordchain_words (channel_id, link, word)
SELECT DISTINCT h.channel_id,
       CASE c.language WHEN 'EN' THEN left(u.word, 1) ELSE split_part(u.word, ' ', 1) END, u.word
  FROM wordchain_chains h
  JOIN wordchain_channels c USING (channel_id)
 CROSS JOIN LATERAL unnest(h.used) AS u(word);

ALTER TABLE wordchain_chains DROP COLUMN used;
