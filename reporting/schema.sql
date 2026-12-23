CREATE TABLE IF NOT EXISTS reports (
  month TEXT NOT NULL, nonce TEXT NOT NULL, version TEXT NOT NULL,
  os TEXT NOT NULL, arch TEXT NOT NULL,
  ytm_starts INTEGER NOT NULL, ytm_failures INTEGER NOT NULL,
  spotify_starts INTEGER NOT NULL, spotify_failures INTEGER NOT NULL,
  unexpected_exits INTEGER NOT NULL,
  PRIMARY KEY (month, nonce)
);

CREATE VIEW IF NOT EXISTS monthly AS
SELECT month, count(*) AS active_installs,
       sum(ytm_starts) AS ytm_starts, sum(spotify_starts) AS spotify_starts,
       sum(ytm_failures) AS ytm_failures, sum(spotify_failures) AS spotify_failures,
       sum(unexpected_exits) AS unexpected_exits,
       round(100.0 * sum(ytm_failures + spotify_failures) /
         nullif(sum(ytm_starts + spotify_starts + ytm_failures + spotify_failures), 0), 2) AS failure_percent
FROM reports GROUP BY month;

CREATE TABLE IF NOT EXISTS feedback (
  day TEXT NOT NULL DEFAULT (date('now')), message TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS feedback_day ON feedback(day);
