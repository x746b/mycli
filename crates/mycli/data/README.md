# Word model

`words.bin.gz` holds counts of English words, word pairs and word triples for the
typing predictions. It contains no text. `tools/build-words.py` builds it from:

- Sentences from [Tatoeba](https://tatoeba.org), licensed under
  [CC BY 2.0 FR](https://creativecommons.org/licenses/by/2.0/fr/). Changed: reduced to counts.
- [OASST2](https://huggingface.co/datasets/OpenAssistant/oasst2) by OpenAssistant, Apache License 2.0.
  Changed: reduced to counts.
