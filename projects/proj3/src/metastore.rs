use crate::models::{
    Error, MultipleProblemsError, MultipleProblemsErrorProblemsInner, ShallowTable, TableSchema,
};

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::{fs, sync::RwLock};
use uuid::Uuid;

const METASTORE_FILE: &str = "metastore.json";

pub type TableId = String;

#[derive(Debug, Serialize, Deserialize)]
pub struct TableFile {
    name: String,
    #[serde(skip)]
    path: PathBuf,
    #[serde(skip)]
    to_delete: AtomicBool,
}

impl TableFile {
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn mark_to_delete(&self) {
        self.to_delete.store(true, Ordering::SeqCst);
    }

    fn mark_to_keep(&self) {
        self.to_delete.store(false, Ordering::SeqCst);
    }
}

impl Drop for TableFile {
    fn drop(&mut self) {
        if self.to_delete.load(Ordering::SeqCst) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableInfo {
    pub schema: TableSchema,
    pub files: Vec<Arc<TableFile>>,
}

struct MetastoreData {
    tables: HashMap<TableId, TableInfo>,
    id_by_name: HashMap<String, TableId>,
}

impl MetastoreData {
    fn new(tables: HashMap<TableId, TableInfo>) -> Self {
        let id_by_name = tables
            .iter()
            .map(|(id, info)| (info.schema.name.clone(), id.clone()))
            .collect();
        Self { tables, id_by_name }
    }

    fn insert(&mut self, table_id: TableId, info: TableInfo) {
        self.id_by_name.insert(info.schema.name.clone(), table_id.clone());
        self.tables.insert(table_id, info);
    }

    fn remove(&mut self, table_id: &TableId) -> Option<TableInfo> {
        let info = self.tables.remove(table_id)?;
        self.id_by_name.remove(&info.schema.name);
        Some(info)
    }

    fn get_by_name(&self, name: &str) -> Option<(&TableId, &TableInfo)> {
        let table_id = self.id_by_name.get(name)?;
        self.tables.get(table_id).map(|info| (table_id, info))
    }
}

pub struct Metastore {
    data: RwLock<MetastoreData>,
    data_dir: PathBuf,
}

impl Metastore {
    pub async fn load_or_new(data_dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(data_dir).await?;

        let mut tables: HashMap<TableId, TableInfo> =
            match fs::read_to_string(data_dir.join(METASTORE_FILE)).await {
                Ok(content) => serde_json::from_str(&content)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => HashMap::new(),
                Err(e) => return Err(e),
            };

        for info in tables.values_mut() {
            for file in &mut info.files {
                if let Some(file) = Arc::get_mut(file) {
                    file.path = data_dir.join(&file.name);
                }
            }
        }

        let metastore = Self {
            data: RwLock::new(MetastoreData::new(tables)),
            data_dir: data_dir.to_path_buf(),
        };
        metastore.startup().await?;
        Ok(metastore)
    }

    pub async fn get_tables(&self) -> Vec<ShallowTable> {
        let lock = self.data.read().await;
        lock.tables
            .iter()
            .map(|(id, info)| ShallowTable {
                table_id: Some(id.clone()),
                name: info.schema.name.clone(),
            })
            .collect()
    }

    pub async fn get_table(&self, table_id: &TableId) -> Result<TableSchema, Error> {
        let lock = self.data.read().await;
        lock.tables
            .get(table_id)
            .map(|info| info.schema.clone())
            .ok_or_else(|| Error {
                message: format!("Table with ID '{table_id}' not found"),
            })
    }

    pub async fn create_table(&self, schema: TableSchema) -> Result<TableId, MultipleProblemsError> {
        let mut problems = validate_schema(&schema);

        let mut lock = self.data.write().await;

        if lock.id_by_name.contains_key(&schema.name) {
            problems.push(MultipleProblemsErrorProblemsInner {
                error: format!("Table with name '{}' already exists", schema.name),
                context: Some(schema.name.clone()),
            });
        }
        if !problems.is_empty() {
            return Err(MultipleProblemsError { problems });
        }

        let table_id = Uuid::new_v4().to_string();
        lock.insert(table_id.clone(), TableInfo { schema, files: Vec::new() });

        if let Err(e) = self.save_metastore_to_disk(&lock.tables).await {
            lock.remove(&table_id);
            return Err(MultipleProblemsError {
                problems: vec![MultipleProblemsErrorProblemsInner {
                    error: format!("Failed to save metastore to disk: {e}"),
                    context: None,
                }],
            });
        }
        Ok(table_id)
    }

    pub async fn delete_table(&self, table_id: &TableId) -> Result<(), Error> {
        let mut lock = self.data.write().await;
        let info = lock.remove(table_id).ok_or_else(|| Error {
            message: format!("Table with ID: {table_id} not found"),
        })?;

        if let Err(e) = self.save_metastore_to_disk(&lock.tables).await {
            lock.insert(table_id.clone(), info);
            return Err(Error {
                message: format!("Failed to save metastore to disk: {e}"),
            });
        }

        for file in &info.files {
            file.mark_to_delete();
        }
        Ok(())
    }

    pub async fn get_table_handle(&self, name: &str) -> Option<(TableId, TableInfo)> {
        let lock = self.data.read().await;
        lock.get_by_name(name)
            .map(|(id, info)| (id.clone(), info.clone()))
    }

    pub fn new_pending_file(&self) -> Arc<TableFile> {
        let name = format!("{}.bin", Uuid::new_v4());
        Arc::new(TableFile {
            path: self.data_dir.join(&name),
            name,
            to_delete: AtomicBool::new(true),
        })
    }

    pub async fn commit_copy(
        &self,
        table_id: &TableId,
        new_file: Arc<TableFile>,
    ) -> Result<(), String> {
        let mut lock = self.data.write().await;

        let Some(info) = lock.tables.get_mut(table_id) else {
            return Ok(());
        };

        info.files.push(new_file.clone());

        if let Err(e) = self.save_metastore_to_disk(&lock.tables).await {
            if let Some(info) = lock.tables.get_mut(table_id) {
                info.files.pop();
            }
            return Err(format!("Failed to save metastore to disk: {e}"));
        }

        new_file.mark_to_keep();
        Ok(())
    }

    async fn save_metastore_to_disk(&self, map: &HashMap<TableId, TableInfo>) -> io::Result<()> {
        let path = self.data_dir.join(METASTORE_FILE);
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(map)?).await?;
        fs::rename(&tmp, &path).await
    }

    async fn startup(&self) -> io::Result<()> {
        let expected_files: Vec<PathBuf> = {
            let lock = self.data.read().await;
            lock.tables
                .values()
                .flat_map(|info| info.files.iter().map(|f| f.path.clone()))
                .collect()
        };

        for file in &expected_files {
            if !fs::try_exists(file).await? {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Data file {} from metastore does not exist", file.display()),
                ));
            }
        }

        let expected_names: HashSet<OsString> = expected_files
            .iter()
            .filter_map(|f| f.file_name().map(|n| n.to_os_string()))
            .collect();

        let mut rd = fs::read_dir(&self.data_dir).await?;
        while let Some(file) = rd.next_entry().await? {
            let path = file.path();
            let unexpected = match path.extension().and_then(|x| x.to_str()) {
                Some("bin") => !expected_names.contains(&file.file_name()),
                Some("tmp") => true,
                _ => false,
            };
            if unexpected {
                fs::remove_file(&path).await?;
            }
        }
        Ok(())
    }
}

fn validate_schema(schema: &TableSchema) -> Vec<MultipleProblemsErrorProblemsInner> {
    let mut problems = Vec::new();

    if schema.name.is_empty() {
        problems.push(MultipleProblemsErrorProblemsInner {
            error: "Table name cannot be empty".to_string(),
            context: Some(schema.name.clone()),
        });
    }
    if schema.columns.is_empty() {
        problems.push(MultipleProblemsErrorProblemsInner {
            error: "Table must have at least one column".to_string(),
            context: Some(schema.name.clone()),
        });
    }

    let mut seen = HashSet::new();
    for column in &schema.columns {
        if column.name.trim().is_empty() {
            problems.push(MultipleProblemsErrorProblemsInner {
                error: "Column name cannot be empty".to_string(),
                context: Some(schema.name.clone()),
            });
        } else if !seen.insert(column.name.as_str()) {
            problems.push(MultipleProblemsErrorProblemsInner {
                error: format!("Duplicate column name '{}'", column.name),
                context: Some(column.name.clone()),
            });
        }
    }
    problems
}
