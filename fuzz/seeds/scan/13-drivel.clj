;;; Drivel in docstrings, to check source code with.
;;; ================================================
(ns drivel.core
  "A software program."
  (:require [clojure.string :as str]))

(defn leverage
  "Returns the the sum of `utilize` and
  synergy."
  [utilize]
  (str "We utilize it." utilize)) ; quick as lightning
