## Docker

Budowanie obrazu (w katalogu `proj3`):

```bash
make docker            # tworzy obraz proj3-db
```

Uruchomienie:

```bash
docker run -p numer_portu:1620 \
    -v /ścieżka/do/plików/csv:/data \
    -v /ścieżka/do/katalogu/plików/bazy:/db \
    proj3-db
```

W samym kontenerze serwer nasłuchuje na porcie `1620`.

- `/data` to katalog z plikami CSV dla zapytań COPY. W `sourceFilepath` podaje się ścieżkę z wnętrza kontenera, np. `"/data/users.csv"`, a nie ścieżkę na hoście.
- `/db` to pliki bazy (`metastore.json` i pliki z danymi tabel). Dane przetrwają restart kontenera.

## Testy

```bash
make test
```

Uruchamia testy z `tests/test.py` (pytest) na kontenerze: buduje obraz, startuje kontener (port `16200` na hoście),
wykonuje testy i usuwa kontener.
Wymaga Dockera i Pythona 3 z modułem `venv`. Port `16200` musi być wolny.

## Założenia

Obsługiwany jest jedynie `SELECT * FROM tabela [LIMIT n]`:

```json
{ "queryDefinition": {
    "columnClauses": [ { "tableName": "users" } ],
    "limitClause": { "limit": 10 }
} }
```
- `columnClauses` musi mieć dokładnie jeden element z `tableName`, **bez pola `columnName`**.
- `whereClause` i `orderByClause` nie są obsługiwane (`POST /query` zwraca błąd 400).

## Model bazy

Na dysku po wywołaniu `put` nie są tworzone żadne pliki z danymi. Pliki tworzone są dopiero po wykonaniu `copy` na danej tabeli. Każde kolejne `copy` tworzy nowy plik zawierający dane tabeli. Gdy przyjdzie `delete`, to nie usuwa on od razu plików danej tabeli. Dopiero w momencie, gdy zakończy się ostatnie zapytanie `select/copy` rozpoczęte wcześniej, odwołujące się do danej tabeli, pliki zostaną fizycznie usunięte. Dzięki temu zapytania widzą stan tabeli z chwili przygotowania planu. Gdy plan zostanie przygotowany, nic nie zmodyfikuje plików, na których jest zakolejkowane zapytanie.

`copy` jest atomowy: dane zapisuje do nowego pliku, który zostaje dopisany do tabeli dopiero po wczytaniu całego CSV. Nowe dane są widoczne tylko dla zapytań wysłanych po zakończeniu `copy`.