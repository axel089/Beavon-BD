# file: main.py

import tkinter as tk
from db_manager import DatabaseHandler
from gui_main import UIManager

class AppController:
    def __init__(self, root):
        self.db_handler = DatabaseHandler()
        self.ui_manager = UIManager(root)
        self.all_databases = []

    def start(self):
        self.ui_manager.show_login_window(self.handle_login_attempt)

    def handle_login_attempt(self, server, user, password):
        try:
            self.db_handler.connect(server, user, password)
            self.ui_manager.show_info("Éxito", "Conexión establecida.")
            self.ui_manager.close_login_window()
            
            self._refresh_db_list()
            
            self.ui_manager.show_db_list_window(
                host=self.db_handler.host,
                databases=self.all_databases,
                search_callback=self.handle_db_search,
                create_callback=self.handle_db_creation,
                delete_callback=self.handle_db_deletion, # Nuevo callback
                on_close_callback=self.handle_exit
            )
        except Exception as e:
            self.ui_manager.show_error("Error de Conexión", str(e))

    def handle_db_search(self, search_term):
        if not search_term:
            filtered_list = self.all_databases
        else:
            filtered_list = [db for db in self.all_databases if search_term.lower() in db.lower()]
        self.ui_manager.update_db_list(filtered_list)

    def handle_db_creation(self, db_name):
        if not db_name:
            self.ui_manager.show_error("Entrada Inválida", "El nombre de la base de datos no puede estar vacío.")
            return
        
        try:
            self.db_handler.create_database(db_name)
            self.ui_manager.show_info("Éxito", f"La base de datos '{db_name}' ha sido creada.")
            self._refresh_db_list()
            self.ui_manager.update_db_list(self.all_databases)
            self.ui_manager.clear_create_entry()
        except (ValueError, ConnectionError) as e:
            self.ui_manager.show_error("Error al Crear", str(e))

    # --- NUEVO MÉTODO ---
    def handle_db_deletion(self):
        """Maneja la lógica para eliminar las bases de datos seleccionadas."""
        selected_dbs = self.ui_manager.get_selected_dbs()
        if not selected_dbs:
            self.ui_manager.show_info("Sin Selección", "Por favor, selecciona una o más bases de datos para eliminar.")
            return

        # Pedir confirmación al usuario
        confirm_msg = (f"¿Estás seguro de que quieres eliminar permanentemente "
                       f"{len(selected_dbs)} base(s) de datos?\n\n"
                       f"({', '.join(selected_dbs)})")
        if not self.ui_manager.show_confirmation("Confirmar Eliminación", confirm_msg):
            return

        # Proceder con la eliminación
        try:
            succeeded, failed = self.db_handler.delete_databases(selected_dbs)
            
            # Construir un mensaje de resultado
            result_message = ""
            if succeeded:
                result_message += f"Bases de datos eliminadas: {', '.join(succeeded)}\n"
            if failed:
                result_message += "\nFallos en la eliminación:\n"
                for db, reason in failed.items():
                    result_message += f"- {db}: {reason}\n"

            self.ui_manager.show_info("Resultado de la Operación", result_message)
            self._refresh_db_list()
            self.ui_manager.update_db_list(self.all_databases)

        except ConnectionError as e:
            self.ui_manager.show_error("Error de Conexión", str(e))

    def _refresh_db_list(self):
        """Método privado para obtener la lista de BDs del modelo y guardarla."""
        try:
            self.all_databases = self.db_handler.get_databases()
        except ConnectionError as e:
            self.ui_manager.show_error("Error", f"Se perdió la conexión al refrescar la lista:\n{e}")
            self.all_databases = []

    def handle_exit(self):
        self.db_handler.close_connection()
        self.ui_manager.root.destroy()

if __name__ == "__main__":
    root_tk = tk.Tk()
    app = AppController(root_tk)
    app.start()