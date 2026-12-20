//! Step 2: the matcher. Each run takes each queue's lease, expires tickets, retries hand-offs left
//! over, builds matchups around their anchors with the rules, balances their teams, claims their
//! tickets with `ticket::claim`, records `MatchFound`, and calls the queue's hand-off.
