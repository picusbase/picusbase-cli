import { useEffect, useState } from 'react';
import {
  callFunction,
  completeLogin,
  currentUser,
  getConfig,
  login,
  logout,
  RecordChangedError,
  records,
  type EntityRecord,
  type RuntimeConfig,
} from './picusbase';

export default function App() {
  const [config, setConfig] = useState<RuntimeConfig>();
  const [user, setUser] = useState(currentUser());
  const [error, setError] = useState<string>();

  useEffect(() => {
    getConfig().then(setConfig).catch((e) => setError(String(e)));
    completeLogin()
      .then(() => setUser(currentUser()))
      .catch((e) => setError(String(e)));
  }, []);

  return (
    <main>
      <header>
        <h1>{{APP_NAME}}</h1>
        <span className="muted">{config?.pinned_project_ref}</span>
        <div className="spacer" />
        {user ? (
          <>
            <span>{user.email ?? user.id}</span>
            <button onClick={() => { logout(); setUser(null); }}>Đăng xuất</button>
          </>
        ) : (
          <button onClick={() => login().catch((e) => setError(String(e)))}>Đăng nhập</button>
        )}
      </header>
      {error && <p className="error">{error}</p>}
      <FunctionPanel />
      <RecordsPanel />
    </main>
  );
}

function FunctionPanel() {
  const [functionKey, setFunctionKey] = useState('');
  const [params, setParams] = useState('{}');
  const [result, setResult] = useState<string>();

  const run = async () => {
    try {
      setResult(JSON.stringify(await callFunction(functionKey, JSON.parse(params)), null, 2));
    } catch (e) {
      setResult(String(e));
    }
  };

  return (
    <section>
      <h2>Gọi function</h2>
      <div className="row">
        <input placeholder="function key" value={functionKey} onChange={(e) => setFunctionKey(e.target.value)} />
        <input value={params} onChange={(e) => setParams(e.target.value)} />
        <button disabled={!functionKey} onClick={run}>Chạy</button>
      </div>
      {result && <pre>{result}</pre>}
    </section>
  );
}

function RecordsPanel() {
  const [entity, setEntity] = useState('');
  const [rows, setRows] = useState<EntityRecord[]>([]);
  const [editing, setEditing] = useState<EntityRecord>();
  const [error, setError] = useState<string>();

  const load = async () => {
    try {
      setError(undefined);
      setEditing(undefined);
      setRows(await records.list(entity));
    } catch (e) {
      setError(String(e));
    }
  };

  const edit = async (id: string) => {
    try {
      setError(undefined);
      setEditing(await records.get(entity, id));
    } catch (e) {
      setError(String(e));
    }
  };

  return (
    <section>
      <h2>Bản ghi entity</h2>
      <div className="row">
        <input placeholder="entity code" value={entity} onChange={(e) => setEntity(e.target.value)} />
        <button disabled={!entity} onClick={load}>Tải</button>
      </div>
      {error && <p className="error">{error}</p>}
      {rows.length > 0 && (
        <table>
          <thead>
            <tr><th>id</th><th>data</th><th /></tr>
          </thead>
          <tbody>
            {rows.map((row) => (
              <tr key={row.id}>
                <td>{row.id}</td>
                <td><code>{JSON.stringify(row.data)}</code></td>
                <td><button onClick={() => edit(row.id)}>Sửa</button></td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {editing && <RecordEditor key={editing.id} entity={entity} record={editing} onSaved={load} />}
    </section>
  );
}

const text = (value: unknown) => (typeof value === 'string' ? value : JSON.stringify(value ?? null));

/** Saves with the version that was read, so that a change made by someone else is not overwritten unseen. */
function RecordEditor({ entity, record, onSaved }: { entity: string; record: EntityRecord; onSaved: () => void }) {
  const [base, setBase] = useState(record);
  const [draft, setDraft] = useState(JSON.stringify(record.data, null, 2));
  const [changed, setChanged] = useState<{ error: RecordChangedError; mine: Record<string, unknown> }>();
  const [error, setError] = useState<string>();

  const save = async (ifMatch?: string) => {
    try {
      setError(undefined);
      setChanged(undefined);
      const mine = JSON.parse(draft) as Record<string, unknown>;
      try {
        await records.update(entity, base.id, mine, { ifMatch });
        onSaved();
      } catch (e) {
        if (!(e instanceof RecordChangedError)) throw e;
        setChanged({ error: e, mine });
      }
    } catch (e) {
      setError(String(e));
    }
  };

  const takeTheirs = (current: EntityRecord) => {
    setBase(current);
    setDraft(JSON.stringify(current.data, null, 2));
    setChanged(undefined);
  };

  return (
    <div>
      <h3>Sửa bản ghi {base.id}</h3>
      <textarea rows={10} value={draft} onChange={(e) => setDraft(e.target.value)} />
      <button onClick={() => save(base.etag)}>Lưu</button>
      {error && <p className="error">{error}</p>}
      {changed && (
        <div className="overlay">
          <div className="dialog" role="dialog" aria-modal="true">
            <h3>
              Bản ghi đã được sửa{changed.error.changedBy && ` bởi ${changed.error.changedBy}`}
              {changed.error.changedAt && ` lúc ${new Date(`${changed.error.changedAt.replace(' ', 'T')}Z`).toLocaleTimeString()}`}
            </h3>
            <p>Bản của bạn chưa được lưu.</p>
            <table>
              <thead>
                <tr><th>Trường</th><th>Đang có</th><th>Bạn nhập</th></tr>
              </thead>
              <tbody>
                {Object.keys(changed.mine)
                  .filter((field) => text(changed.error.current.data[field]) !== text(changed.mine[field]))
                  .map((field) => (
                    <tr key={field}>
                      <td>{field}</td>
                      <td>{text(changed.error.current.data[field])}</td>
                      <td>{text(changed.mine[field])}</td>
                    </tr>
                  ))}
              </tbody>
            </table>
            <div className="row">
              <button onClick={() => takeTheirs(changed.error.current)}>Lấy bản mới</button>
              <button onClick={() => save(changed.error.current.etag)}>Ghi đè bằng bản của tôi</button>
              <button onClick={() => setChanged(undefined)}>Đóng</button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
