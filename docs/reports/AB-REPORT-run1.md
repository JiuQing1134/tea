# Tessera A/B Report

- provider: deepseek
- model: deepseek-flash
- tasks: 4

### baseline (bare provider loop)

- tasks: 4 · success: 4/4 (100%)
- avg steps: 4.75 · tokens in: 66748 · out: 1763 · cache read: 59776 · cache hit rate: 47.2%
- total duration: 13786 ms

### tessera (full harness)

- tasks: 4 · success: 4/4 (100%)
- avg steps: 5.00 · tokens in: 73147 · out: 2124 · cache read: 56960 · cache hit rate: 43.8%
- total duration: 14433 ms

| task | arm | success | steps | tool calls | tokens in | out | cache read | duration ms | check |
|---|---|---|---|---|---|---|---|---|---|
| create_config | baseline | PASS | 4 | 3 | 13618 | 417 | 9856 | 3108 |  |
| create_config | tessera | PASS | 5 | 5 | 17671 | 550 | 13696 | 3352 |  |
| sum_files | baseline | PASS | 3 | 4 | 9872 | 185 | 9216 | 1659 |  |
| sum_files | tessera | PASS | 3 | 4 | 10049 | 191 | 6400 | 1608 |  |
| rename_file | baseline | PASS | 5 | 6 | 17043 | 428 | 16000 | 3463 |  |
| rename_file | tessera | PASS | 4 | 4 | 13492 | 239 | 9600 | 2082 |  |
| update_docs | baseline | PASS | 7 | 7 | 26215 | 733 | 24704 | 5556 |  |
| update_docs | tessera | PASS | 8 | 8 | 31935 | 1144 | 27264 | 7391 |  |
