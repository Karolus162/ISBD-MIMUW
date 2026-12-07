import subprocess
import time
from pathlib import Path

import pytest
import requests

PROJ3_DIR = Path(__file__).resolve().parent.parent
PORT = 16200
URL = f"http://localhost:{PORT}"
CONTAINER = "proj3-test"
VOLUME = "proj3-test-db"
COLUMNS = [{"name": "id", "type": "INT64"}, {"name": "name", "type": "VARCHAR"}]


def docker(*args):
    subprocess.run(["docker", *args], check=True, capture_output=True)

def wait_for_server():
    for _ in range(100):
        try:
            requests.get(f"{URL}/system/info")
            return
        except requests.ConnectionError:
            time.sleep(0.1)
    raise RuntimeError("serwer nie wystartował")

@pytest.fixture(scope="module", autouse=True)
def container(tmp_path_factory):
    csv_dir = tmp_path_factory.mktemp("csv")
    (csv_dir / "users.csv").write_text('name,id\n"Baciński, Karol",1\nkb448449,2\n')
    (csv_dir / "big.csv").write_text("".join(f"{i},name_{i}\n" for i in range(200_000)))

    subprocess.run(["docker", "build", "-q", "-f", "Dockerfile", "-t", "proj3-db", ".."],
                   cwd=PROJ3_DIR, check=True, capture_output=True)
    subprocess.run(["docker", "rm", "-f", CONTAINER], capture_output=True)
    subprocess.run(["docker", "volume", "rm", VOLUME], capture_output=True)
    docker("run", "-d", "--name", CONTAINER, "-p", f"{PORT}:1620",
           "-v", f"{csv_dir}:/data", "-v", f"{VOLUME}:/db", "proj3-db")
    wait_for_server()
    yield
    subprocess.run(["docker", "rm", "-f", CONTAINER], capture_output=True)
    subprocess.run(["docker", "volume", "rm", VOLUME], capture_output=True)

def create_table(name):
    response = requests.put(f"{URL}/table", json={"name": name, "columns": COLUMNS})
    assert response.status_code == 200
    return response.json()

def submit(definition):
    return requests.post(f"{URL}/query", json={"queryDefinition": definition})

def wait(query_id):
    for _ in range(300):
        status = requests.get(f"{URL}/query/{query_id}").json()["status"]
        if status in ("COMPLETED", "FAILED"):
            return status
        time.sleep(0.1)
    raise TimeoutError(query_id)

def copy(table, csv_file, **options):
    response = submit({"sourceFilepath": f"/data/{csv_file}", "destinationTableName": table, **options})
    assert response.status_code == 200
    return response.json()

def select(table):
    response = submit({"columnClauses": [{"tableName": table}]})
    assert response.status_code == 200
    return response.json()

def select_result(table):
    query_id = select(table)
    assert wait(query_id) == "COMPLETED"
    return requests.get(f"{URL}/result/{query_id}").json()

def test_system_info():
    info = requests.get(f"{URL}/system/info").json()
    assert info["interfaceVersion"] == "2.1.0"
    assert info["author"] == "kb448449"

def test_tables():
    table_id = create_table("t_tables")
    assert requests.get(f"{URL}/table/{table_id}").json() == {"name": "t_tables", "columns": COLUMNS}
    assert {"tableId": table_id, "name": "t_tables"} in requests.get(f"{URL}/tables").json()

    duplicate = requests.put(f"{URL}/table", json={"name": "t_tables", "columns": COLUMNS})
    assert duplicate.status_code == 400

    assert requests.delete(f"{URL}/table/{table_id}").status_code == 200
    assert requests.get(f"{URL}/table/{table_id}").status_code == 404

def test_copy_and_select():
    create_table("t_copy")
    query_id = copy("t_copy", "users.csv", destinationColumns=["name", "id"], doesCsvContainHeader=True)
    assert wait(query_id) == "COMPLETED"
    assert select_result("t_copy") == [{"rowCount": 2, "columns": [[1, 2], ["Baciński, Karol", "kb448449"]]}]

def test_invalid_queries_are_rejected():
    create_table("t_invalid")
    assert submit({"columnClauses": [{"tableName": "nie_ma"}]}).status_code == 400
    assert submit({"columnClauses": [{"tableName": "t_invalid", "columnName": "id"}]}).status_code == 400
    assert submit({"sourceFilepath": "/data/nie_ma.csv", "destinationTableName": "t_invalid"}).status_code == 400

def test_result_limit_and_flush():
    create_table("t_result")
    wait(copy("t_result", "users.csv", destinationColumns=["name", "id"], doesCsvContainHeader=True))
    query_id = select("t_result")
    wait(query_id)

    limited = requests.get(f"{URL}/result/{query_id}", json={"rowLimit": 1}).json()
    assert limited[0]["rowCount"] == 1
    flushed = requests.get(f"{URL}/result/{query_id}", json={"flushResult": True}).json()
    assert flushed[0]["rowCount"] == 2
    assert requests.get(f"{URL}/result/{query_id}").status_code == 400

def test_select_during_copy_sees_old_data():
    create_table("t_snapshot")
    copy_id = copy("t_snapshot", "big.csv")
    select_id = select("t_snapshot")

    wait(select_id)
    assert requests.get(f"{URL}/result/{select_id}").json()[0]["rowCount"] == 0
    assert wait(copy_id) == "COMPLETED"
    assert select_result("t_snapshot")[0]["rowCount"] == 200_000

def test_delete_does_not_break_running_select():
    table_id = create_table("t_delete")
    wait(copy("t_delete", "big.csv"))
    select_id = select("t_delete")

    assert requests.delete(f"{URL}/table/{table_id}").status_code == 200
    assert wait(select_id) == "COMPLETED"
    assert requests.get(f"{URL}/result/{select_id}").json()[0]["rowCount"] == 200_000

def test_data_survives_restart():
    table_id = create_table("t_restart")
    wait(copy("t_restart", "users.csv", destinationColumns=["name", "id"], doesCsvContainHeader=True))

    docker("restart", CONTAINER)
    wait_for_server()

    assert {"tableId": table_id, "name": "t_restart"} in requests.get(f"{URL}/tables").json()
    assert select_result("t_restart")[0]["rowCount"] == 2