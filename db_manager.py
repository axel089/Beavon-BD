# file: db_manager.py

import mysql.connector
from mysql.connector import Error

# Lista de BDs del sistema que no deberían borrarse
PROTECTED_DATABASES = ['mysql', 'information_schema', 'performance_schema', 'sys']

class DatabaseHandler:
    # ... (el resto de la clase permanece igual)
    def __init__(self):
        self.connection = None
        self.host = None
        self.user = None

    def connect(self, host, user, password):
        try:
            self.connection = mysql.connector.connect(host=host, user=user, password=password)
            if self.connection.is_connected():
                self.host = host
                self.user = user
                return True
        except Error as e:
            raise ConnectionError(f"Error al conectar a la base de datos: {e}")

    def get_databases(self):
        if not self.connection or not self.connection.is_connected():
            raise ConnectionError("No hay una conexión activa.")
        databases = []
        cursor = self.connection.cursor()
        cursor.execute("SHOW DATABASES;")
        for db in cursor:
            databases.append(db[0])
        cursor.close()
        return databases

    def create_database(self, db_name):
        if not self.connection or not self.connection.is_connected():
            raise ConnectionError("No hay una conexión activa.")
        # Validación un poco más robusta para evitar inyección SQL simple
        # Los nombres de BD no deben contener caracteres especiales, espacios, etc.
        if not db_name or not (db_name.isalnum() or '_' in db_name):
            raise ValueError("El nombre de la base de datos es inválido.")
        cursor = self.connection.cursor()
        try:
            cursor.execute(f"CREATE DATABASE `{db_name}`") # Usar backticks es más seguro
            print(f"Base de datos '{db_name}' creada exitosamente.")
        except Error as e:
            raise ValueError(f"No se pudo crear la base de datos: {e}")
        finally:
            cursor.close()
            
    # --- NUEVO MÉTODO ---
    def delete_databases(self, db_names):
        """
        Elimina una lista de bases de datos.
        Devuelve una tupla (succeeded_list, failed_dict)
        """
        if not self.connection or not self.connection.is_connected():
            raise ConnectionError("No hay una conexión activa.")
        
        succeeded = []
        failed = {}
        cursor = self.connection.cursor()
        for db_name in db_names:
            if db_name in PROTECTED_DATABASES:
                failed[db_name] = "Base de datos del sistema protegida."
                continue
            try:
                # Usar backticks para nombres que puedan ser palabras clave
                cursor.execute(f"DROP DATABASE `{db_name}`")
                succeeded.append(db_name)
            except Error as e:
                failed[db_name] = str(e)
        cursor.close()
        return succeeded, failed

    def close_connection(self):
        if self.connection and self.connection.is_connected():
            self.connection.close()
            print("Conexión a la BD cerrada.")