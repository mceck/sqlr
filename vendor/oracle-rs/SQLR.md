# oracle-rs in sqlr

This is oracle-rs 0.1.7 (<https://github.com/stiang/oracle-rs>, MIT or Apache-2.0) as
published on crates.io, without its tests. sqlr uses it through `[patch.crates-io]`.

What is different:

- The packet that resets the connection after an error has the length servers with large
  packets expect. They closed the connection, and the error was lost with it.
- An answer is read to its end. What was left of one larger than a packet was taken as the
  answer to the next statement.
- A large answer is not read again from its start at every packet: 20 MB took 13 s.
- Rows after the first 100 can be fetched. Cursors that are done are closed, also the one of a
  PL/SQL block.
- Requests larger than a packet are split.
- A connection whose last answer was not read (the call was given up) is closed.
- The place of an error, and the warning of a program that does not compile, can be read.
- A running statement can be cancelled.
- Numbers such as 0.01 are not sent ten times as large.
- All types are decoded: see `parse_column_value`.

Go back to the published crate when a release has the same.
