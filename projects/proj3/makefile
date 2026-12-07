.PHONY: docker test clean

docker:
	docker build -f Dockerfile -t proj3-db ..

test:
	python3 -m venv tests/.venv
	tests/.venv/bin/pip install -q pytest requests
	tests/.venv/bin/pytest -v tests/test.py

clean:
	rm -rf tests/.venv tests/__pycache__ .pytest_cache
	-docker rmi proj3-db