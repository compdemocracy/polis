"""Job listing in the Delphi CLI. No live queue required."""

import sys
from unittest.mock import MagicMock, Mock

import pytest
from botocore.exceptions import ClientError

from polismath.delphi_storage.resource import PostgresResource
from scripts import delphi_cli as cli


def test_all_merges_newest_jobs_across_statuses():
    db = Mock()
    table = db.Table.return_value
    items = {
        "PENDING": [{"job_id": "first", "created_at": "2025-01-01"}],
        "COMPLETED": [{"job_id": "last", "created_at": "2025-01-03"}],
        "AWAITING_RECHECK": [{"job_id": "middle", "created_at": "2025-01-02"}],
    }

    def query(**kwargs):
        assert kwargs["IndexName"] == "StatusCreatedIndex"
        assert kwargs["ScanIndexForward"] is False
        assert kwargs["Limit"] == 2
        return {"Items": items.get(kwargs["ExpressionAttributeValues"][":status"], [])}

    table.query.side_effect = query
    jobs = cli.list_jobs(db, limit=2)
    assert [job["job_id"] for job in jobs] == ["last", "middle"]
    table.scan.assert_not_called()


def test_postgres_reads_the_whole_queue_once(monkeypatch):
    monkeypatch.setenv("DELPHI_RESULT_ENV", "generated")
    connection = MagicMock()
    cursor = connection.cursor.return_value.__enter__.return_value
    cursor.fetchall.side_effect = [
        [
            ({"job_id": "a", "status": "QUEUED", "created_at": "2025-01-01"},),
            ({"job_id": "b", "status": "PARKED", "created_at": "2025-01-03"},),
        ],
        [],  # No archived jobs.
    ]
    jobs = cli.list_jobs(PostgresResource(connection), limit=1)
    assert [job["job_id"] for job in jobs] == ["b"]


def test_filtered_list_follows_pages_only_until_the_limit():
    db = Mock()
    query = db.Table.return_value.query
    cursor = {"job_id": "newer", "status": "COMPLETED", "created_at": "2025-02-01"}
    older = {"job_id": "older", "status": "COMPLETED", "created_at": "2025-01-01"}
    query.side_effect = [
        {"Items": [cursor], "LastEvaluatedKey": cursor},
        {"Items": [older], "LastEvaluatedKey": older},
    ]

    assert cli.list_jobs(db, "COMPLETED", limit=2) == [cursor, older]
    first, second = query.call_args_list
    assert first.kwargs["ExpressionAttributeValues"] == {":status": "COMPLETED"}
    assert second.kwargs["ExclusiveStartKey"] == cursor
    assert second.kwargs["Limit"] == 1


def test_other_queue_errors_are_not_silenced():
    db = Mock()
    db.Table.return_value.query.side_effect = ClientError(
        {"Error": {"Code": "AccessDeniedException"}}, "Query"
    )
    with pytest.raises(ClientError, match="AccessDeniedException"):
        cli.list_jobs(db)


def test_invalid_limit_fails_before_connecting(monkeypatch):
    setup = Mock()
    monkeypatch.setattr(cli, "setup_dynamodb", setup)
    monkeypatch.setattr(sys, "argv", ["delphi_cli.py", "list", "--limit", "0"])
    with pytest.raises(SystemExit) as exc:
        cli.main()
    assert exc.value.code == 2
    setup.assert_not_called()


def test_interactive_uses_configured_queue_and_recovers_when_missing(monkeypatch, capsys):
    setup = Mock()
    setup.return_value.Table.return_value.query.side_effect = ClientError(
        {"Error": {"Code": "ResourceNotFoundException"}}, "Query"
    )
    monkeypatch.setattr(cli, "setup_dynamodb", setup)
    monkeypatch.setattr(cli, "Progress", MagicMock())
    monkeypatch.setattr(cli.Prompt, "ask", Mock(side_effect=["2", "PENDING", "5"]))
    monkeypatch.setattr(sys, "argv", [
        "delphi_cli.py", "--interactive", "--endpoint-url", "http://localhost:8000",
        "--region", "eu-west-1",
    ])

    cli.main()

    setup.assert_called_once_with(endpoint_url="http://localhost:8000", region="eu-west-1")
    assert "Delphi_JobQueue" in capsys.readouterr().err


def test_missing_queue_is_not_an_empty_result(monkeypatch, capsys):
    db = Mock()
    db.Table.return_value.query.side_effect = ClientError(
        {"Error": {"Code": "ResourceNotFoundException"}}, "Query"
    )
    monkeypatch.setattr(cli, "setup_dynamodb", lambda **kwargs: db)
    monkeypatch.setattr(sys, "argv", ["delphi_cli.py", "list", "--status", "PENDING"])
    with pytest.raises(SystemExit) as exc:
        cli.main()
    assert exc.value.code == 1
    assert "StatusCreatedIndex" in capsys.readouterr().err
